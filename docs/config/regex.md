# REGEX Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**13 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Python regexes; capture layout matters as well as syntax.

### `REGEX.RING_PATTERN`

Captured/compiled in frozen `AshaParserSettings`; session reconstruction required. Application preflight rejects invalid syntax. Empty values select canonical defaults. Direct parser construction preserves its warning-and-default syntax fallback. At least one capture is required; first up-to-eight numeric captures retain the historical ordered stats contract. Malformed captures drop the frame with a warning; extra captures are ignored.

Python regex parsing ASHA ring/drop/silence statistics and optional RSSI captures. Preserve the expected capture ordering; malformed groups can break monitoring even if the regex compiles.

**Default:**

```json
"Ring Occupancy:\\s*(\\d+)\\s+High:\\s*(\\d+)\\s+Ring Dropped:\\s*(\\d+)\\s+Total:\\s*(\\d+)\\s+Adapter Dropped:\\s*(\\d+)\\s+Total:\\s*(\\d+)\\s+Silence:\\s*(\\d+)\\s+Total:\\s*(\\d+)(?:\\s+Rssi:\\s*(\\d+),\\s*(\\d+))?"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `ASHA.SINK.PARSER.RING_PATTERN` (CLI `--asha-sink-parser-ring-pattern`, ENV `ASHA_ASHA_SINK_PARSER_RING_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-ring-pattern`
- **Environment:** `ASHA_REGEX_RING_PATTERN`

### `REGEX.DFU_PATTERN`

Independent automatic DFU exclusion identity, used only when APP.FILTER_DFU is true. Default matches a standalone DFU token case-insensitively; Python Unicode word boundaries treat letters/digits/underscore as word characters.

**Default:**

```json
"(?i)\\bDFU\\b"
```

**Values / validation:** nonempty Python regex; cached at construction, session reconstruction.

- **Canonical name:** `BLUETOOTH.DISCOVERY.FILTERS.DFU_PATTERN` (CLI `--bluetooth-discovery-filters-dfu-pattern`, ENV `ASHA_BLUETOOTH_DISCOVERY_FILTERS_DFU_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-dfu-pattern`
- **Environment:** `ASHA_REGEX_DFU_PATTERN`

### `REGEX.DEVICE_PATTERN`

Regex shared by scanner records and BluetoothCache device lists; address is capture group 1 and name group 3 (at least three groups required). Scanner grammar is cached in DiscoveryRegexSettings; cache has its own captured compiled pattern. Empty application input is rejected. Session reconstruction.

Shared scanner/cache Device grammar, with address group 1 and name group 3. Scanner uses frozen DiscoveryRegexSettings; BluetoothCache captures its own configured compiled pattern. Empty application input is rejected.

**Default:**

```json
"^Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) (.*)$"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `BLUETOOTH.DISCOVERY.ENUMERATION.DEVICE_PATTERN` (CLI `--bluetooth-discovery-enumeration-device-pattern`, ENV `ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_DEVICE_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-device-pattern`
- **Environment:** `ASHA_REGEX_DEVICE_PATTERN`

### `REGEX.NEW_PATTERN`

Regex for new-device scan lines; scanner reads MAC group 1 and name group 3. Frozen DiscoveryRegexSettings requires at least three groups. Empty selects the canonical default; session reconstruction is required.

**Default:**

```json
"^\\[NEW\\] Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) (.*)$"
```

**Values / validation:** string; must compile as a Python regex; at least 3 capture groups.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.NEW_PATTERN` (CLI `--bluetooth-discovery-scan-new-pattern`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_NEW_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-new-pattern`
- **Environment:** `ASHA_REGEX_NEW_PATTERN`

### `REGEX.CHG_PATTERN`

Regex for scan name-change lines. Frozen DiscoveryRegexSettings requires at least three groups: address 1, name 3. Empty selects the canonical default; malformed syntax/layout rejected in preflight. Session reconstruction.

**Default:**

```json
"^\\[CHG\\] Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) Name: (.*)$"
```

**Values / validation:** string; must compile as a Python regex; at least 3 capture groups.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.CHG_PATTERN` (CLI `--bluetooth-discovery-scan-chg-pattern`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_CHG_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-chg-pattern`
- **Environment:** `ASHA_REGEX_CHG_PATTERN`

### `REGEX.MAC_PATTERN`

Connector address-admission regex, cached in DiscoveryRegexSettings. Existing match (not fullmatch) semantics remain; empty selects canonical default. Does not change BlueZ identity rules or prove connection. Session reconstruction.

Regex validating colon-separated Bluetooth address text; changing it does not change BlueZ device identity rules.

**Default:**

```json
"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `BLUETOOTH.DISCOVERY.FILTERS.MAC_PATTERN` (CLI `--bluetooth-discovery-filters-mac-pattern`, ENV `ASHA_BLUETOOTH_DISCOVERY_FILTERS_MAC_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-mac-pattern`
- **Environment:** `ASHA_REGEX_MAC_PATTERN`

### `REGEX.CRIT_PATTERN`

Captured/compiled in frozen `AshaParserSettings`; session reconstruction required. Application preflight rejects invalid syntax. Empty values select canonical defaults. Direct parser construction preserves its warning-and-default syntax fallback. Event precedence remains unchanged; regex compilation does not validate the meaning or execution cost of a pattern.

Regex recognizing critical ASHA output; a match can kill/restart the sink via existing policy. Broadening this pattern can cause destructive false positives.

**Default:**

```json
"(Connected: false|Assertion !m_sock|InProgress|NoReply|Timeout was reached|Failed: Not connected|Removing Sink)"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `ASHA.SINK.PARSER.CRIT_PATTERN` (CLI `--asha-sink-parser-crit-pattern`, ENV `ASHA_ASHA_SINK_PARSER_CRIT_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-crit-pattern`
- **Environment:** `ASHA_REGEX_CRIT_PATTERN`

### `REGEX.READY_PATTERN`

Captured/compiled in frozen `AshaParserSettings`; session reconstruction required. Application preflight rejects invalid syntax. Empty values select canonical defaults. Direct parser construction preserves its warning-and-default syntax fallback. Event precedence remains unchanged; regex compilation does not validate the meaning or execution cost of a pattern.

Regex recognizing ASHA readiness-related output; parser event classification and APP.TIMEOUT_QS watchdog are separate from GTK GATT readiness.

**Default:**

```json
"(Connection Ready Callback Set|Properties read callback)"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `ASHA.SINK.PARSER.READY_PATTERN` (CLI `--asha-sink-parser-ready-pattern`, ENV `ASHA_ASHA_SINK_PARSER_READY_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-ready-pattern`
- **Environment:** `ASHA_REGEX_READY_PATTERN`

### `REGEX.REMOVE_PATTERN`

Captured/compiled in frozen `AshaParserSettings`; session reconstruction required. Application preflight rejects invalid syntax. Empty values select canonical defaults. Direct parser construction preserves its warning-and-default syntax fallback. At least one capture is required; an absent optional name capture produces an empty name.

Regex capturing a removed-device description from ASHA output; retain its capture group.

**Default:**

```json
"Removing bluetooth device\\s+(.+)"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `ASHA.SINK.PARSER.REMOVE_PATTERN` (CLI `--asha-sink-parser-remove-pattern`, ENV `ASHA_ASHA_SINK_PARSER_REMOVE_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-remove-pattern`
- **Environment:** `ASHA_REGEX_REMOVE_PATTERN`

### `REGEX.VOLUME_PERCENT`

Regex extracting percentage volume from pactl output; group 1 must contain the numeric percentage.

**Default:**

```json
"Volume:.*?(\\d+)%"
```

**Values / validation:** Python regex with at least one capture group; session restart required.

- **Canonical name:** `AUDIO.ROUTING.VOLUME_PERCENT` (CLI `--audio-routing-volume-percent`, ENV `ASHA_AUDIO_ROUTING_VOLUME_PERCENT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-volume-percent`
- **Environment:** `ASHA_REGEX_VOLUME_PERCENT`

### `REGEX.GATT_UUID_SHORT_PATTERN`

Regex validating four-hex-digit short UUIDs in the bluetoothctl pool; full UUIDs use the separate long pattern.

**Default:**

```json
"^[0-9a-fA-F]{4}$"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_UUID_SHORT_PATTERN` (CLI `--bluetooth-gatt-write-gatt-uuid-short-pattern`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_UUID_SHORT_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-gatt-uuid-short-pattern`
- **Environment:** `ASHA_REGEX_GATT_UUID_SHORT_PATTERN`

### `REGEX.GATT_UUID_LONG_PATTERN`

Regex validating 128-bit hyphenated UUID text in the pool; not an arbitrary characteristic name.

**Default:**

```json
"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_UUID_LONG_PATTERN` (CLI `--bluetooth-gatt-write-gatt-uuid-long-pattern`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_UUID_LONG_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-gatt-uuid-long-pattern`
- **Environment:** `ASHA_REGEX_GATT_UUID_LONG_PATTERN`

### `REGEX.GATT_VALUE_PATTERN`

Regex validating CLI GATT hexadecimal value text, optionally prefixed 0x. Validation is not a physical range/volume guarantee.

**Default:**

```json
"^(0[xX])?[0-9a-fA-F]+$"
```

**Values / validation:** string; must compile as a Python regex.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_VALUE_PATTERN` (CLI `--bluetooth-gatt-write-gatt-value-pattern`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_VALUE_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--regex-gatt-value-pattern`
- **Environment:** `ASHA_REGEX_GATT_VALUE_PATTERN`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

## Frozen discovery regex profile and capture-layout validation

`DiscoveryRegexSettings` captures four existing settings and caches their compiled
patterns before manager-owned resources:

- `REGEX.NEW_PATTERN`: scanner new-device record, address group 1 and name group 3.
- `REGEX.CHG_PATTERN`: scanner name-change record, the same required capture layout.
- `REGEX.DEVICE_PATTERN`: scanner plain Device record; also captured independently by
  BluetoothCache for known-device enumeration. It is not a fixed cache parser.
- `REGEX.MAC_PATTERN`: connector address-admission regex. Existing `match`, not
  `fullmatch`, behavior remains. It does not redefine BlueZ identity or prove connectivity.

The existing resolver and global preflight reject malformed syntax; all three record
patterns require at least three capture groups. This closes CHG's missing-layout
validation, which previously allowed a syntactically valid pattern to fail when the
scanner accessed group 3. Valid regex compilation/group counts do not prove capture
meaning, address authenticity or bounded matching time. Pathological regex execution
and broader scanner/connector admission policy remain separate work.

Application empty NEW/CHG/MAC strings retain their established canonical-default
fallback. Empty DEVICE remains rejected by application preflight. The direct legacy
manager API deliberately retains its syntax compatibility behavior: nondefault malformed
NEW/CHG patterns take the characterized fatal/config-error path; malformed DEVICE/MAC
patterns warn and fall back. Direct empty/None inputs still select defaults. The old
helper remains available, with its characterization tests unchanged. The legacy fatal
heuristic is not presented as evidence that a value actually came from CLI.

Manager stores a frozen profile and supplies its compiled objects to scanner and
connector contexts. Changes to source configuration or the original manager settings
cannot alter these existing consumers. No operational recompile or live refresh is
introduced. All four settings require **session reconstruction**, not a partial backend
restart. Their defaults, existing ENV/CLI aliases and scanner match precedence remain
unchanged. This does not freeze every other field in BluetoothManagerSettings or other
shared context values; broader conversion remains pending.

## Activated APP.FILTER_DFU — user-selected independent DFU rule

Historical in-memory inspection of historical_workfiles.zip and the v3 manual-pairing
archive found registration/migration but no operative DFU identity rule. The user was
asked specifically and selected **any standalone case-insensitive DFU token** rather
than just the existing Example Hearing Aid DFU blacklist label. This decision activates
one of the originally inactive controls, reducing that backlog from 23 to **22**.

- `APP.FILTER_DFU=True` (existing default) rejects names matching the independent DFU
  pattern before scanner submission/processed bookkeeping, before scanner callback
  execution, during connector admission, and before secondary reconnect queue/bookkeeping.
- `APP.FILTER_DFU=False` skips only this gate. Explicit BLACKLIST exclusions still apply;
  this setting is not a blacklist enable switch or a bypass of other target/mode rules.
- New `REGEX.DFU_PATTERN` defaults to `(?i)\bDFU\b`, keeping the identity parser
  configurable rather than hardcoded. Python Unicode word boundaries apply: letters,
  digits and underscore are word characters. `target dfu` and `DFU-target` match;
  `preDFU`, `DFUish`, `_DFU`, `DFU_`, `éDFU`, and `DFU9` do not.
- Manual GATT/Pair controls remain separate. A real manual-GATT consumer with mocked
  backend still writes to a connected DFU-named device. This policy does not stop the
  radio discovering devices, remove BlueZ objects/bonds, close the backend, disconnect
  existing devices, or globally disable GATT/advertising/health checks.

Both settings resolve through the existing architecture into frozen DfuFilterSettings
with a cached compiled regex, validated before owner resources. Manager shares its
profile with scanner and connector; reconnect independently captures the same resolved
settings. Session reconstruction required; editing sources cannot change a running
owner or cancel an already-running operation. Empty/malformed regex and malformed
boolean are rejected, including malformed regex when the gate is disabled. Python
regex syntax validation does not guarantee bounded matching time or identity accuracy.

**Intentional baseline change:** True was previously ignored. It now rejects standalone
DFU names even when BLACKLIST is empty or customized. No other default value changed,
but activating this old default changes effective automatic admission.
One configurable regex (`REGEX.DFU_PATTERN`) was added. No new retries/writes
or manual-control restrictions were introduced.

CLI: `--app-filter-dfu` / `--no-app-filter-dfu`, `--regex-dfu-pattern`.
Default-namespace ENV: `ASHA_APP_FILTER_DFU`, `ASHA_REGEX_DFU_PATTERN`.


