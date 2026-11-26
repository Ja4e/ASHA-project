# HARDWARE_PROFILES Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**4 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Optional hardware-matched configuration profiles: discovery of Wi-Fi (PCI) and USB Bluetooth hardware through sysfs and a separate profile file whose settings sit below the user's own configuration. Profile file format, matching policy and precedence are described in docs/hardware_profiles.md in the repository.

### `HARDWARE_PROFILES.CACHE_ENABLED`

True (the default) keeps the discovered hardware inventory (not the selected profile) in HARDWARE_PROFILES.CACHE_PATH and, at the next start, re-validates it against the current sysfs (every entry's identifiers, class, driver binding and interface relationships) instead of re-running the full discovery. Any difference, an unsupported or malformed cache or a validation that cannot be completed causes fresh discovery and a rewritten cache; a cache that cannot be read or written never prevents startup. Only used when HARDWARE_PROFILES.ENABLED is true and at least one profile is defined. False performs fresh discovery every time and neither reads nor writes the cache. This switch and HARDWARE_PROFILES.CACHE_PATH cannot be set by a profile.

PLACEHOLDER

**Default:**

```json
true
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `APP.HARDWARE_PROFILES.CACHE_ENABLED` (CLI `--app-hardware-profiles-cache-enabled`, ENV `ASHA_APP_HARDWARE_PROFILES_CACHE_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--hardware-profiles-cache-enabled`
- **Environment:** `ASHA_HARDWARE_PROFILES_CACHE_ENABLED`

### `HARDWARE_PROFILES.CACHE_PATH`

Hardware inventory cache file. Empty (the default) is hardware_inventory_cache.json in the directory of the application configuration file (APP.CONFIG_PATH, normally ~/.config/asha_manager/). '~' expands to the user home; a relative path is taken relative to that same directory, never the working directory. Missing parent directories are created when the cache is written.

PLACEHOLDER

**Default:**

```json
""
```

**Values / validation:** string path; session restart required.

- **Canonical name:** `APP.HARDWARE_PROFILES.CACHE_PATH` (CLI `--app-hardware-profiles-cache-path`, ENV `ASHA_APP_HARDWARE_PROFILES_CACHE_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--hardware-profiles-cache-path`
- **Environment:** `ASHA_HARDWARE_PROFILES_CACHE_PATH`

### `HARDWARE_PROFILES.CONFIG_PATH`

Profile definition file. Empty (the default) is hardware_profiles.json in the directory of the application configuration file (APP.CONFIG_PATH, normally ~/.config/asha_manager/). '~' expands to the user home; a relative path is taken relative to that same directory, never the working directory. With HARDWARE_PROFILES.ENABLED a missing file is created (with its parent directories) as an inert {"profiles": {}}; an existing file is never overwritten.

**Default:**

```json
""
```

**Values / validation:** string path; session restart required.

- **Canonical name:** `APP.HARDWARE_PROFILES.CONFIG_PATH` (CLI `--app-hardware-profiles-config-path`, ENV `ASHA_APP_HARDWARE_PROFILES_CONFIG_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--hardware-profiles-config-path`
- **Environment:** `ASHA_HARDWARE_PROFILES_CONFIG_PATH`

### `HARDWARE_PROFILES.ENABLED`

True discovers the machine's Wi-Fi (PCI) and USB Bluetooth hardware through Linux sysfs, matches it against the profile definitions in HARDWARE_PROFILES.CONFIG_PATH and applies the matching profile's settings BELOW the user's own configuration: ENV > CLI > the user's JSON > the profile > registry defaults. A missing profile file or no matching profile changes nothing; malformed or invalid definitions are a configuration error. False (the default) performs no hardware discovery and reads no profile file. This switch, HARDWARE_PROFILES.CONFIG_PATH and the settings that locate configuration (APP.CONFIG_*, ENV.*) cannot be set by a profile.

**Default:**

```json
false
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `APP.HARDWARE_PROFILES.ENABLED` (CLI `--app-hardware-profiles-enabled`, ENV `ASHA_APP_HARDWARE_PROFILES_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--hardware-profiles-enabled`
- **Environment:** `ASHA_HARDWARE_PROFILES_ENABLED`
