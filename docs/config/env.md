# ENV Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**11 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Environment compatibility and trace tokens; not a second resolver.

### `ENV.PRI_O_KEY`

Absolute compatibility environment name for APP.PRIMARY_DEVICES. Canonical APP primary ENV wins; selected variable then beats CLI/JSON (with ENV.CLI_OVER_ENV true, CLI beats both ENV names). Existing comma-separated/JSON string-list grammar. Captured by loader; new session required. Name nonempty, without NUL/= or surrounding whitespace. Manual controls independent.

**Default:**

```json
"PRI_O"
```

**Values / validation:** string.

- **Canonical name:** `RUNTIME.ENV.PRI_O_KEY` (CLI `--runtime-env-pri-o-key`, ENV `ASHA_RUNTIME_ENV_PRI_O_KEY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-pri-o-key`
- **Environment:** `ASHA_ENV_PRI_O_KEY`

### `ENV.SEC_O_KEY`

Absolute compatibility environment name for APP.SECONDARY_DEVICES. Canonical APP secondary ENV wins; selected variable then beats CLI/JSON (with ENV.CLI_OVER_ENV true, CLI beats both ENV names). Existing comma-separated/JSON string-list grammar. Captured by loader; new session required. Name nonempty, without NUL/= or surrounding whitespace. Manual controls independent.

**Default:**

```json
"SEC_O"
```

**Values / validation:** string.

- **Canonical name:** `RUNTIME.ENV.SEC_O_KEY` (CLI `--runtime-env-sec-o-key`, ENV `ASHA_RUNTIME_ENV_SEC_O_KEY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-sec-o-key`
- **Environment:** `ASHA_ENV_SEC_O_KEY`

### `ENV.DELAY_SECONDS_KEY`

Environment-variable name used for connection-delay seconds, normally ASHA_DELAY_CONNECTION_SECONDS. This explicit compatibility name is used instead of the canonical ASHA_DELAY_CONNECTION_SECONDS lookup when customized.

Captured in frozen `ConnectionDelaySettings.env_delay_key`; session reconstruction.
Nonempty name without NUL or `=`; shell-identifier restrictions are not imposed.
Actual seconds resolution and preflight use the same explicit name. A selected name
that is absent does not fall back to a different canonical ENV spelling. Explicit
False on DELAY.CONNECTION_ENABLED still defeats positive-seconds enable shorthand.
No operational environment reads after construction. See workspace CONFIGURATION.md.

**Default:** `"ASHA_DELAY_CONNECTION_SECONDS"`

**Values / validation:** string.

- **Canonical name:** `RUNTIME.ENV.DELAY_SECONDS_KEY` (CLI `--runtime-env-delay-seconds-key`, ENV `ASHA_RUNTIME_ENV_DELAY_SECONDS_KEY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-delay-seconds-key`
- **Environment:** `ASHA_ENV_DELAY_SECONDS_KEY` (default namespace)

### `ENV.TRUTHY_VALUES`

Nonempty list of case-insensitive tokens that explicitly enable the D-Bus trace gate at INFO level. Scalar tokens (numbers, booleans) are compared as text; tokens must not be blank (a blank token would match an unset trace value). A token also in FALSY_VALUES counts as truthy. Does not replace the generic boolean parser's tokens.

**Default:**

```json
[
  "1",
  "true",
  "yes",
  "on"
]
```

**Values / validation:** nonempty list of nonblank scalar tokens; session restart required.

- **Canonical name:** `RUNTIME.ENV.TRUTHY_VALUES` (CLI `--runtime-env-truthy-values`, ENV `ASHA_RUNTIME_ENV_TRUTHY_VALUES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-truthy-values`
- **Environment:** `ASHA_ENV_TRUTHY_VALUES`

### `ENV.FALSY_VALUES`

Nonempty list of case-insensitive tokens suppressing D-Bus trace lines. Scalar tokens are compared as text; tokens must not be blank. TRUTHY_VALUES wins for a token in both lists. Other/empty trace values use default DEBUG-level tracing.

**Default:**

```json
[
  "0",
  "false",
  "no",
  "off"
]
```

**Values / validation:** nonempty list of nonblank scalar tokens; session restart required.

- **Canonical name:** `RUNTIME.ENV.FALSY_VALUES` (CLI `--runtime-env-falsy-values`, ENV `ASHA_RUNTIME_ENV_FALSY_VALUES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-falsy-values`
- **Environment:** `ASHA_ENV_FALSY_VALUES`

### `ENV.PREFIX`

Prefix for canonical environment overrides, captured once when the loader is constructed. Bootstrap anchor ASHA_ENV_PREFIX always retains its name. Resolution: anchor ENV > CLI > JSON > direct-construction fallback > DEFAULTS. Empty string selects unprefixed canonical names. Explicit ENV.*_KEY names remain absolute (including delay, tracing and restart handoff); they are not renamed.

Selects the canonical environment-variable prefix at loader construction.
The fixed bootstrap anchor is `ASHA_ENV_PREFIX`; it does not rename itself.
Precedence is anchor ENV > `--env-prefix` > JSON `ENV.PREFIX` > direct-construction
fallback > the registered default. For example, `ASHA_ENV_PREFIX=AID_` selects
`AID_GTK_WINDOW_WIDTH`, without falling back to `ASHA_GTK_WINDOW_WIDTH`.

Empty prefix selects unprefixed names such as `GTK_WINDOW_WIDTH`. Explicit
`ENV.*_KEY` values (including delay, tracing and restart handoff) stay absolute;
their default names are not silently rewritten. A prefix inside JSON cannot
locate that same JSON file; use ENV or CLI for configuration-path bootstrapping.

The loader caches a frozen namespace policy. Source changes do not retarget an
existing loader; reconstruct/restart the session. Catalog ENV names are shown
for the default namespace.

**Default:**

```json
"ASHA_"
```

**Values / validation:** literal string without NUL or =; random/static wrappers unsupported. Changes require a new loader/session; they do not retarget a running loader.

- **Canonical name:** `RUNTIME.ENV.PREFIX` (CLI `--runtime-env-prefix`, ENV `ASHA_ENV_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-prefix`
- **Environment:** `ASHA_ENV_PREFIX`

### `ENV.GATT_VOLUME_OVERRIDE_KEY`

Absolute environment name for the automatic primary AND secondary volume-default override. Unset leaves class defaults unchanged; set requires one hex byte (optional 0x); both configured class values are still checked against the same grammar. Existing per-device/loudness selection remains authoritative; manual GTK values/prefill are independent. Frozen AutomaticVolumeDefaults at session construction; no operational ENV reads, live refresh, extra writes or retries.

Absolute environment name for a session-captured override of both automatic volume defaults. Existing per-device/loudness selection remains; manual GTK is independent.

**Default:**

```json
"ASHA_GATT_VOLUME_OVERRIDE"
```

**Values / validation:** string.

- **Canonical name:** `RUNTIME.ENV.GATT_VOLUME_OVERRIDE_KEY` (CLI `--runtime-env-gatt-volume-override-key`, ENV `ASHA_RUNTIME_ENV_GATT_VOLUME_OVERRIDE_KEY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-gatt-volume-override-key`
- **Environment:** `ASHA_ENV_GATT_VOLUME_OVERRIDE_KEY`

### `ENV.DBUS_TRACE_KEY`

Environment-variable name that supplies DBUS.TRACE from the environment, normally ASHA_DBUS_TRACE (then the canonical name is not consulted). Customizes trace logging only, not D-Bus execution/retries.

**Default:**

```json
"ASHA_DBUS_TRACE"
```

**Values / validation:** nonempty environment name without NUL or =; session restart required.

- **Canonical name:** `RUNTIME.ENV.DBUS_TRACE_KEY` (CLI `--runtime-env-dbus-trace-key`, ENV `ASHA_RUNTIME_ENV_DBUS_TRACE_KEY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-dbus-trace-key`
- **Environment:** `ASHA_ENV_DBUS_TRACE_KEY`

### `ENV.LOCK_FD_KEY`

Environment name carrying an inherited lock descriptor number. acquire() removes it and ENV.LOCK_PATH_KEY from the environment and adopts the descriptor only when both were set, it refers to this instance's lock file (same device and inode) and it holds or can take the exclusive flock. Nothing in this application sets it; an external launcher must use the same name.

**Default:**

```json
"_ASHA_LOCK_FD"
```

**Values / validation:** nonempty environment name without NUL or '=', different from ENV.LOCK_PATH_KEY; session restart required.

- **Canonical name:** `RUNTIME.ENV.LOCK_FD_KEY` (CLI `--runtime-env-lock-fd-key`, ENV `ASHA_RUNTIME_ENV_LOCK_FD_KEY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-lock-fd-key`
- **Environment:** `ASHA_ENV_LOCK_FD_KEY`

### `ENV.LOCK_PATH_KEY`

Environment name that must accompany ENV.LOCK_FD_KEY for a lock handoff; acquire() removes it. Only its presence is checked: the value is not compared, because the descriptor is verified against this instance's own lock path.

**Default:**

```json
"_ASHA_LOCK_PATH"
```

**Values / validation:** nonempty environment name without NUL or '=', different from ENV.LOCK_FD_KEY; session restart required.

- **Canonical name:** `RUNTIME.ENV.LOCK_PATH_KEY` (CLI `--runtime-env-lock-path-key`, ENV `ASHA_RUNTIME_ENV_LOCK_PATH_KEY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-lock-path-key`
- **Environment:** `ASHA_ENV_LOCK_PATH_KEY`

### `ENV.CLI_OVER_ENV`

Which source wins when a setting is given both on the command line and in the environment. False keeps ENV > CLI > JSON > DEFAULTS; True selects CLI > ENV > JSON > DEFAULTS. Only those two tiers swap: file and default fallbacks, aliases, coercion and validation are unchanged, and the winning raw value is coerced and validated exactly as before. Captured once when the loader is constructed. This setting and ENV.PREFIX always resolve ENV > CLI > JSON; a file-only value cannot change how the config file itself is located (APP.CONFIG_PATH, APP.CONFIG_ENCODING).

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `RUNTIME.ENV.CLI_OVER_ENV` (CLI `--runtime-env-cli-over-env`, ENV `ASHA_RUNTIME_ENV_CLI_OVER_ENV`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--env-cli-over-env`
- **Environment:** `ASHA_ENV_CLI_OVER_ENV`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


