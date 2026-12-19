# LOG Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**25 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Logging presentation; protocol-sensitive formats and optional colors.

### `LOG.FORMAT`

Python logging %-style record format; placeholders such as %(asctime)s, %(levelname)s and %(message)s must remain valid.

**Default:**

```json
"%(asctime)s [%(levelname)s] %(message)s"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.FORMAT` (CLI `--logging-output-format`, ENV `ASHA_LOGGING_OUTPUT_FORMAT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-format`
- **Environment:** `ASHA_LOG_FORMAT`

### `LOG.ZBUS_DEBUG`

The zbus-internal debug gate: Zbus's own tracing events (the per-message "Sending message…", "Message received on the socket..", "Waiting for message on the socket.." firehose — several DEBUG lines per D-Bus message, in BOTH processes; the sink's copy arrives as [SINK-OUTPUT] lines) are silenced by default EVEN under APP.DEBUG=true, so application debug lines stay readable. True re-enables them. Zbus/zvariant WARN and ERROR events always flow regardless — real transport failures are never hidden. The manager reads this setting; the sink receives it as the ASHA_LOG_ZBUS_DEBUG environment variable on every launch.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `LOGGING.LEVELS.ZBUS_DEBUG` (CLI `--logging-levels-zbus-debug`, ENV `ASHA_LOGGING_LEVELS_ZBUS_DEBUG`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-zbus-debug`
- **Environment:** `ASHA_LOG_ZBUS_DEBUG`


### `LOG.DATE_FORMAT`

strftime-style timestamp format used by logging, e.g. %H:%M:%S. Changes display only, not timeout clocks.

**Default:**

```json
"%H:%M:%S"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.DATE_FORMAT` (CLI `--logging-output-date-format`, ENV `ASHA_LOGGING_OUTPUT_DATE_FORMAT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-date-format`
- **Environment:** `ASHA_LOG_DATE_FORMAT`

### `LOG.CMD_ERROR_PREVIEW_CHARS`

Maximum characters of failed-command output included in subprocess-cache error logging; not an I/O buffer size.

**Default:**

```json
200
```

**Values / validation:** integer; minimum 20; maximum 10000.

- **Canonical name:** `LOGGING.DIAGNOSTICS.CMD_ERROR_PREVIEW_CHARS` (CLI `--logging-diagnostics-cmd-error-preview-chars`, ENV `ASHA_LOGGING_DIAGNOSTICS_CMD_ERROR_PREVIEW_CHARS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-cmd-error-preview-chars`
- **Environment:** `ASHA_LOG_CMD_ERROR_PREVIEW_CHARS`

### `LOG.COLOR_INFO`

Terminal color for info messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"GREEN"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_INFO` (CLI `--logging-output-color-info`, ENV `ASHA_LOGGING_OUTPUT_COLOR_INFO`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-info`
- **Environment:** `ASHA_LOG_COLOR_INFO`

### `LOG.COLOR_WARN`

Terminal color for warn messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"YELLOW"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_WARN` (CLI `--logging-output-color-warn`, ENV `ASHA_LOGGING_OUTPUT_COLOR_WARN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-warn`
- **Environment:** `ASHA_LOG_COLOR_WARN`

### `LOG.COLOR_ERR`

Terminal color for err messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"RED"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_ERR` (CLI `--logging-output-color-err`, ENV `ASHA_LOGGING_OUTPUT_COLOR_ERR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-err`
- **Environment:** `ASHA_LOG_COLOR_ERR`

### `LOG.COLOR_DEBUG`

Terminal color for debug messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"CYAN"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_DEBUG` (CLI `--logging-output-color-debug`, ENV `ASHA_LOGGING_OUTPUT_COLOR_DEBUG`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-debug`
- **Environment:** `ASHA_LOG_COLOR_DEBUG`

### `LOG.COLOR_CONFIG`

Terminal color for config messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"MAGENTA"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_CONFIG` (CLI `--logging-output-color-config`, ENV `ASHA_LOGGING_OUTPUT_COLOR_CONFIG`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-config`
- **Environment:** `ASHA_LOG_COLOR_CONFIG`

### `LOG.COLOR_ASHA`

Terminal color for asha messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"BLUE"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_ASHA` (CLI `--logging-output-color-asha`, ENV `ASHA_LOGGING_OUTPUT_COLOR_ASHA`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-asha`
- **Environment:** `ASHA_LOG_COLOR_ASHA`

### `LOG.COLOR_GATT`

Terminal color for gatt messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"CYAN"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_GATT` (CLI `--logging-output-color-gatt`, ENV `ASHA_LOGGING_OUTPUT_COLOR_GATT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-gatt`
- **Environment:** `ASHA_LOG_COLOR_GATT`

### `LOG.COLOR_AUDIO`

Terminal color for audio messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"MAGENTA"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_AUDIO` (CLI `--logging-output-color-audio`, ENV `ASHA_LOGGING_OUTPUT_COLOR_AUDIO`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-audio`
- **Environment:** `ASHA_LOG_COLOR_AUDIO`

### `LOG.COLOR_RECONN`

Terminal color for reconn messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"MAGENTA"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_RECONN` (CLI `--logging-output-color-reconn`, ENV `ASHA_LOGGING_OUTPUT_COLOR_RECONN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-reconn`
- **Environment:** `ASHA_LOG_COLOR_RECONN`

### `LOG.COLOR_DELAY`

Terminal color for delay messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"CYAN"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_DELAY` (CLI `--logging-output-color-delay`, ENV `ASHA_LOGGING_OUTPUT_COLOR_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-delay`
- **Environment:** `ASHA_LOG_COLOR_DELAY`

### `LOG.COLOR_GTK`

Terminal color for gtk messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"CYAN"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_GTK` (CLI `--logging-output-color-gtk`, ENV `ASHA_LOGGING_OUTPUT_COLOR_GTK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-gtk`
- **Environment:** `ASHA_LOG_COLOR_GTK`

### `LOG.COLOR_CONN_INFO`

Terminal color for conn info messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"BLUE"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_CONN_INFO` (CLI `--logging-output-color-conn-info`, ENV `ASHA_LOGGING_OUTPUT_COLOR_CONN_INFO`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-conn-info`
- **Environment:** `ASHA_LOG_COLOR_CONN_INFO`

### `LOG.COLOR_CONN_SUCCESS`

Terminal color for conn success messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"GREEN"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_CONN_SUCCESS` (CLI `--logging-output-color-conn-success`, ENV `ASHA_LOGGING_OUTPUT_COLOR_CONN_SUCCESS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-conn-success`
- **Environment:** `ASHA_LOG_COLOR_CONN_SUCCESS`

### `LOG.COLOR_CONN_ERROR`

Terminal color for conn error messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"RED"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_CONN_ERROR` (CLI `--logging-output-color-conn-error`, ENV `ASHA_LOGGING_OUTPUT_COLOR_CONN_ERROR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-conn-error`
- **Environment:** `ASHA_LOG_COLOR_CONN_ERROR`

### `LOG.COLOR_CONN_WARNING`

Terminal color for conn warning messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"YELLOW"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_CONN_WARNING` (CLI `--logging-output-color-conn-warning`, ENV `ASHA_LOGGING_OUTPUT_COLOR_CONN_WARNING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-conn-warning`
- **Environment:** `ASHA_LOG_COLOR_CONN_WARNING`

### `LOG.COLOR_DEV_PRIMARY`

Terminal color for dev primary messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"GREEN"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_DEV_PRIMARY` (CLI `--logging-output-color-dev-primary`, ENV `ASHA_LOGGING_OUTPUT_COLOR_DEV_PRIMARY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-dev-primary`
- **Environment:** `ASHA_LOG_COLOR_DEV_PRIMARY`

### `LOG.COLOR_DEV_SECONDARY`

Terminal color for dev secondary messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"YELLOW"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_DEV_SECONDARY` (CLI `--logging-output-color-dev-secondary`, ENV `ASHA_LOGGING_OUTPUT_COLOR_DEV_SECONDARY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-dev-secondary`
- **Environment:** `ASHA_LOG_COLOR_DEV_SECONDARY`

### `LOG.COLOR_DEV_DEVICE`

Terminal color for dev device messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"BLUE"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_DEV_DEVICE` (CLI `--logging-output-color-dev-device`, ENV `ASHA_LOGGING_OUTPUT_COLOR_DEV_DEVICE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-dev-device`
- **Environment:** `ASHA_LOG_COLOR_DEV_DEVICE`

### `LOG.COLOR_PKTLOSS`

Terminal color for pktloss messages. Colorama Fore names: BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE, LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX, RESET. Empty/unknown names or unavailable colorama yield no color; log level is unchanged.

**Default:**

```json
"YELLOW"
```

**Values / validation:** string.

- **Canonical name:** `LOGGING.OUTPUT.COLOR_PKTLOSS` (CLI `--logging-output-color-pktloss`, ENV `ASHA_LOGGING_OUTPUT_COLOR_PKTLOSS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-color-pktloss`
- **Environment:** `ASHA_LOG_COLOR_PKTLOSS`

### `LOG.REDACT_SENSITIVE`

Redact sensitive identifiers and paths in log output.

**Default:**

```json
false
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `LOGGING.OUTPUT.REDACT_SENSITIVE` (CLI `--logging-output-redact-sensitive`, ENV `ASHA_LOGGING_OUTPUT_REDACT_SENSITIVE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-redact-sensitive`
- **Environment:** `ASHA_LOG_REDACT_SENSITIVE`

### `LOG.REDACT_EXTRA`

Additional literal tokens to redact from log output when redaction is enabled.

**Default:**

```json
[]
```

**Values / validation:** list of strings. Session restart required.

- **Canonical name:** `LOGGING.OUTPUT.REDACT_EXTRA` (CLI `--logging-output-redact-extra`, ENV `ASHA_LOGGING_OUTPUT_REDACT_EXTRA`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--log-redact-extra`
- **Environment:** `ASHA_LOG_REDACT_EXTRA`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


