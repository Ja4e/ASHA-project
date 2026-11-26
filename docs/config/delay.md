# DELAY Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**5 registered settings**, captured with `ENV.DELAY_SECONDS_KEY` in frozen
`ConnectionDelaySettings`. Session reconstruction required. Reset/rearm is not a
configuration refresh. The gate now uses a monotonic deadline, not a timer thread.
Completion is logged when expiry is observed. See workspace `CONFIGURATION.md`
for validation, explicit environment-name precedence and behavior differences.

### `DELAY.CONNECTION_SECONDS`

Seconds the connection-delay gate stays active; 0 has no positive waiting interval. Uses ENV.DELAY_SECONDS_KEY for the custom environment spelling. Monotonic expiry is observed on gate queries; no timer thread is created. Not APP.PRE_CONNECT_DELAY.

**Default:** `5.0`

**Values / validation:** number; minimum 0.

- **Canonical name:** `BLUETOOTH.CONNECTION.DELAY.CONNECTION_SECONDS` (CLI `--bluetooth-connection-delay-connection-seconds`, ENV `ASHA_BLUETOOTH_CONNECTION_DELAY_CONNECTION_SECONDS`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionDelaySettings.connection_seconds`
- **CLI:** `--delay-connection-seconds`
- **Environment:** `ASHA_DELAY_CONNECTION_SECONDS` (default namespace; seconds uses ENV.DELAY_SECONDS_KEY)
- **Refresh:** session reconstruction

### `DELAY.CONNECTION_ENABLED`

True enables the post-connection delay gate; False explicitly disables it. Historical positive-seconds ENV/CLI shorthand enables only when no explicit enable value was supplied.

**Default:** `false`

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.DELAY.CONNECTION_ENABLED` (CLI `--bluetooth-connection-delay-connection-enabled`, ENV `ASHA_BLUETOOTH_CONNECTION_DELAY_CONNECTION_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionDelaySettings.enabled`
- **CLI:** `--delay-connection-enabled`
- **Environment:** `ASHA_DELAY_CONNECTION_ENABLED` (default namespace; seconds uses ENV.DELAY_SECONDS_KEY)
- **Refresh:** session reconstruction

### `DELAY.ONLY_AFTER_BOTH`

True starts this delay only after at least one primary AND one secondary are registered; False allows it without both classes. Can prevent delay activation in role-only mode.

**Default:** `true`

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.DELAY.ONLY_AFTER_BOTH` (CLI `--bluetooth-connection-delay-only-after-both`, ENV `ASHA_BLUETOOTH_CONNECTION_DELAY_ONLY_AFTER_BOTH`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionDelaySettings.only_after_both`
- **CLI:** `--delay-only-after-both`
- **Environment:** `ASHA_DELAY_ONLY_AFTER_BOTH` (default namespace; seconds uses ENV.DELAY_SECONDS_KEY)
- **Refresh:** session reconstruction

### `DELAY.APPLY_TO`

'all' accepts both triggering roles; 'primary' only primary; 'secondary' only secondary. Does not change which devices are otherwise eligible to connect.

**Default:** `"all"`

**Values / validation:** string; choices 'all', 'primary', 'secondary'.

- **Canonical name:** `BLUETOOTH.CONNECTION.DELAY.APPLY_TO` (CLI `--bluetooth-connection-delay-apply-to`, ENV `ASHA_BLUETOOTH_CONNECTION_DELAY_APPLY_TO`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionDelaySettings.apply_to`
- **CLI:** `--delay-apply-to`
- **Environment:** `ASHA_DELAY_APPLY_TO` (default namespace; seconds uses ENV.DELAY_SECONDS_KEY)
- **Refresh:** session reconstruction

### `DELAY.RESET_AFTER_DISCONNECT`

True clears the current delay deadline on an eligible disconnect so a later connection can arm it again; False leaves the existing delay state alone.

**Default:** `true`

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.DELAY.RESET_AFTER_DISCONNECT` (CLI `--bluetooth-connection-delay-reset-after-disconnect`, ENV `ASHA_BLUETOOTH_CONNECTION_DELAY_RESET_AFTER_DISCONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionDelaySettings.reset_after_disconnect`
- **CLI:** `--delay-reset-after-disconnect`
- **Environment:** `ASHA_DELAY_RESET_AFTER_DISCONNECT` (default namespace; seconds uses ENV.DELAY_SECONDS_KEY)
- **Refresh:** session reconstruction


