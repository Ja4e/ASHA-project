# SCAN Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**11 registered settings.** Frozen scanner profile, cached command bytes and copied
argv. Session reconstruction required; partial restart retains the scanner. Supported
repeated command: `scan on/off/le/bredr` only. See workspace `CONFIGURATION.md` for
validation, compatibility fallback, owned-stream cleanup and unfinished scanner work.
`SCAN.DBUS_POLL_INTERVAL` remains a direct-wiring fallback, not an independent
production poll control; that application-semantics audit is still pending.

### Automatic-discovery enable gate

`APP.POLL_DEVICES_ENABLED=False` now disables all scanner-owned discovery/dispatch,
per explicit user choice. Manual controls remain independent. Captured at construction;
no live refresh. Default True preserves existing behavior. See the APP page and
workspace CONFIGURATION.md for boundaries; this is not a global Bluetooth-activity switch.

### Producer lifecycle update

Timed-out producer workers remain owned; duplicate/overlapping restart is refused and
logged. Joins occur outside the lifecycle lock, self-join is avoided, and permanent
stop is terminal for this instance. Concurrent permanent-stop intent is retained.
Startup failure retains any already-started predecessor and attempts native discovery
rollback. Stop completion refers to producer workers, not radio success or completion
of running connect-pool jobs. See workspace CONFIGURATION.md for remaining boundaries.

### `SCAN.ENCODING`

Text codec for scanner subprocess output, not its scan command. Decoder state is per child; split multibyte characters are reassembled across reads.

**Default:**

```json
"utf-8"
```

**Values / validation:** utf-8, ascii or iso8859-1, including codec aliases.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.ENCODING` (CLI `--bluetooth-discovery-scan-encoding`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_ENCODING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--scan-encoding`
- **Environment:** `ASHA_SCAN_ENCODING`

### `SCAN.DECODE_ERRORS`

Standard scanner output decoding policy. Default ignore preserves malformed-byte handling; strict fails the current stream and uses normal owned cleanup/backoff. No incomplete final record is dispatched.

**Default:**

```json
"ignore"
```

**Values / validation:** ignore, replace, strict, backslashreplace, surrogateescape or surrogatepass.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.DECODE_ERRORS` (CLI `--bluetooth-discovery-scan-decode-errors`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_DECODE_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--scan-decode-errors`
- **Environment:** `ASHA_SCAN_DECODE_ERRORS`

### `SCAN.LINE_DELIM`

Text delimiter separating scanner records. A delimiter may cross reads. Record whitespace is still stripped.

**Default:**

```json
"\n"
```

**Values / validation:** nonempty text encodable in SCAN.ENCODING.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.LINE_DELIM` (CLI `--bluetooth-discovery-scan-line-delim`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_LINE_DELIM`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--scan-line-delim`
- **Environment:** `ASHA_SCAN_LINE_DELIM`

### `SCAN.MAX_LINE_CHARS`

Maximum decoded characters per scanner record, excluding delimiter. Zero preserves historically unlimited records. Oversized records are discarded through their next delimiter; never dispatch a truncated suffix. Retained tail bound: this limit plus at most len(LINE_DELIM)-1 characters; current read/decode allocations are separate, not a total memory bound.

**Default:**

```json
0
```

**Values / validation:** integer 0..sys.maxsize; 0 = unlimited.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.MAX_LINE_CHARS` (CLI `--bluetooth-discovery-scan-max-line-chars`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_MAX_LINE_CHARS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--scan-max-line-chars`
- **Environment:** `ASHA_SCAN_MAX_LINE_CHARS`

### `SCAN.DBUS_POLL_INTERVAL`

Compatibility fallback for known-device enumeration cadence in direct/minimal wiring when poll_interval is None or numeric zero. Production's registered SCAN.POLL_INTERVAL wins; not an independent application/native poll timer. Validated but inactive in production (SCAN.POLL_INTERVAL minimum is 0.1).

**Default:** `2.0`

**Values / validation:** number > 0 and <= threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.DBUS_POLL_INTERVAL` (CLI `--bluetooth-discovery-scan-dbus-poll-interval`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_DBUS_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ScannerSettings.dbus_poll_interval`
- **CLI:** `--scan-dbus-poll-interval`
- **Environment:** `ASHA_SCAN_DBUS_POLL_INTERVAL` (default namespace)
- **Refresh:** session reconstruction

### `SCAN.COMMAND`

Interactive command line starting scan, normally 'scan on'. Canonical spelling ahead of ON_CMD within the same source tier. Supported repeatable profile: scan on/off/le/bredr only; arbitrary verbs and multiline commands are rejected.

**Default:** `"scan on"`

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.COMMAND` (CLI `--bluetooth-discovery-scan-command`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ScannerSettings.scan_command`
- **CLI:** `--scan-command`
- **Environment:** `ASHA_SCAN_COMMAND` (default namespace)
- **Refresh:** session reconstruction

### `SCAN.RESTART_DELAY`

Interruptible seconds before restarting a failed/exited scan process, after owned child/pipe cleanup. Stop wakes the delay; not a controller power-cycle delay. Zero preserves immediate retry.

**Default:** `1.0`

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.RESTART_DELAY` (CLI `--bluetooth-discovery-scan-restart-delay`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_RESTART_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ScannerSettings.restart_delay`
- **CLI:** `--scan-restart-delay`
- **Environment:** `ASHA_SCAN_RESTART_DELAY` (default namespace)
- **Refresh:** session reconstruction

### `SCAN.POLL_INTERVAL`

Seconds between known-device enumeration passes feeding connection admission. BT_CACHE.TTL can reuse results, so polls do not always cause a new external query.

**Default:** `2.0`

**Values / validation:** number; minimum 0.1; maximum 300.0.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.POLL_INTERVAL` (CLI `--bluetooth-discovery-scan-poll-interval`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ScannerSettings.poll_interval`
- **CLI:** `--scan-poll-interval`
- **Environment:** `ASHA_SCAN_POLL_INTERVAL` (default namespace)
- **Refresh:** session reconstruction

### `SCAN.WRAPPER_CMD`

argv prefix for interactive scan process, default stdbuf -oL to reduce child output buffering. Empty list disables the wrapper; piping alone may not make the child flush. One unwrapped fallback occurs only for ENOENT before Popen succeeds; permission/resource failures and subsequent pipe/read failures retain the wrapper.

**Default:** `["stdbuf", "-oL"]`

**Values / validation:** list.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.WRAPPER_CMD` (CLI `--bluetooth-discovery-scan-wrapper-cmd`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_WRAPPER_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ScannerSettings.scan_wrapper_cmd`
- **CLI:** `--scan-wrapper-cmd`
- **Environment:** `ASHA_SCAN_WRAPPER_CMD` (default namespace)
- **Refresh:** session reconstruction

### `SCAN.ON_CMD`

Compatibility alias consumed through SCAN.COMMAND. At each source tier COMMAND wins if both are supplied; ENV outranks CLI/file across both spellings.

**Default:** `"scan on"`

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.COMMAND` (CLI `--bluetooth-discovery-scan-command`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ScannerSettings.scan_command`
- **CLI:** `--scan-on-cmd`
- **Environment:** `ASHA_SCAN_ON_CMD` (default namespace)
- **Refresh:** session reconstruction

## Output framing additions

Four new registered scanner policies replace the previously hardcoded output framing:

| Key | Default | Meaning |
|---|---|---|
| `SCAN.ENCODING` | `utf-8` | Output text codec: utf-8, ascii or iso8859-1; standard aliases accepted. |
| `SCAN.DECODE_ERRORS` | `ignore` | Standard handler: ignore, replace, strict, backslashreplace, surrogateescape or surrogatepass. |
| `SCAN.LINE_DELIM` | `"\n"` | Nonempty decoded record delimiter, encodable in the selected codec. |
| `SCAN.MAX_LINE_CHARS` | `0` | Maximum decoded record characters, excluding delimiter and before whitespace stripping; zero means unlimited. |

These use the existing DEFAULTS → ENV > CLI > JSON resolver, global preflight and
frozen ScannerSettings; no alternate configuration mechanism. They require session
reconstruction. CLI flags are `--scan-encoding`, `--scan-decode-errors`,
`--scan-line-delim`, `--scan-max-line-chars`; default-namespace ENV names are
`ASHA_SCAN_ENCODING`, `ASHA_SCAN_DECODE_ERRORS`, `ASHA_SCAN_LINE_DELIM`,
`ASHA_SCAN_MAX_LINE_CHARS`. Explicit zero overrides positive values at lower source tiers.

The codec is normalized and its incremental-decoder factory cached before resources.
Each child gets fresh decoder/overflow state. Multi-byte characters and delimiters can
cross read boundaries. A process restart cannot join an old child's partial character,
text tail or overflow state to a new child's output. The old positional ScannerSettings
constructor remains compatible. Native enumeration does not consume subprocess framing.

**Default-preserving except a demonstrated bug fix:** defaults retain UTF-8, ignore,
newline and unlimited records. Valid characters split across reads are now preserved,
where independently decoding each chunk previously dropped them. This can restore a
name-filter match for a non-ASCII device name. Invalid bytes still follow ignore by
default. Whitespace stripping and discard of unterminated EOF remain unchanged. Strict
malformed-byte errors propagate to the existing scanner error/cleanup/backoff path;
there is no final decode/dispatch of an incomplete EOF record. Output encoding does
not change the separately validated UTF-8 `scan on/off/le/bredr` command bytes.

For a positive limit, a complete oversized record is skipped. If an unfinished record
exceeds the limit, the scanner discards through the next complete delimiter; it never
dispatches a truncated suffix as a new record. It retains only a possible delimiter
prefix while discarding and warns once per oversized record. Pending normal text is
bounded by `MAX_LINE_CHARS + len(LINE_DELIM) - 1`, plus the supported codec's small
partial-character state. Current raw read, decoded-chunk and concatenation allocations
are separate: this is **not** a hard peak-memory bound. Zero deliberately retains the
historical unlimited-tail behavior. These settings are scanner-specific, not aliases
for the separate ASHA/PARSER stream profile.

### `SCAN.RECONCILE_INTERVAL`

Scanner's slow reconciliation interval in seconds for keeping discovered devices in sync.

**Default:**

```json
30.0
```

**Values / validation:** number; minimum 0.1; maximum 3600.0. Session restart required.

- **Canonical name:** `BLUETOOTH.SCAN.RECONCILE_INTERVAL` (CLI `--bluetooth-scan-reconcile_interval`, ENV `ASHA_BLUETOOTH_SCAN_RECONCILE_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--scan-reconcile_interval`
- **Environment:** `ASHA_SCAN_RECONCILE_INTERVAL`

## Discovery grammar ownership

The scanner now receives cached patterns from frozen `DiscoveryRegexSettings` for
REGEX.NEW_PATTERN, CHG_PATTERN and DEVICE_PATTERN. All require address group 1 and
name group 3; CHG's missing capture-count preflight is fixed. The same manager profile
supplies MAC_PATTERN to connector admission. Session reconstruction required; no regex
hot refresh. See Configuration-REGEX and workspace CONFIGURATION.md for compatibility
fallbacks and limits. Device-name/filter and other shared-context policies are not
collectively certified by this profile.


