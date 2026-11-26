# CMD Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**6 registered settings**, plus the related `LOG.CMD_ERROR_PREVIEW_CHARS` limit.
All are captured in frozen `CmdSettings` through canonical resolution and require
session reconstruction. There is no live refresh. The old subprocess-cache import
re-exports the same canonical class; it is not a separate configuration mechanism.

Timeout wrappers are validated across their whole domain and sampled once per
policy. Direct construction also produces a numeric timeout, not a wrapper string.
No-settings direct calls use a captured factory-default policy.

Each policy instance owns an independent cache. Capacity is an exact **per-owner
entry limit**, not bytes or concurrent processes. Hits update LRU order. Releasing
the policy allows cache reclamation. A fresh attempt invalidates its older result;
zero TTL bypasses reuse/storage and also invalidates that result. Only the latest-
started attempt may publish, so slow older completions cannot overwrite newer
results. Separate explicit requests are not coalesced or automatically retried.

Timeout/exception returns None; nonzero exit output remains available for caller
diagnostics but is not cached. A cached result or successful exit does not establish
current remote device state. See workspace `CONFIGURATION.md` for compatibility
changes and limitations, including unbounded output bytes and untracked external
execution context. Existing default values are unchanged; TTL defaults to zero.

### `CMD.DEFAULT_TIMEOUT`

Default seconds for cached subprocess commands when no per-operation override is supplied; sampled once per immutable command policy. Also normalized for direct cached_cmd use; not a global Bluetooth timeout.

**Default:**

```json
"random:8.0,12.0"
```

**Validation:** float; minimum 0.1; maximum 300.0; numeric wrappers, whole-domain validation and one sample.

**Values / validation:** number; minimum 0.1; maximum 300.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `RUNTIME.IO.COMMAND.DEFAULT_TIMEOUT` (CLI `--runtime-io-command-default-timeout`, ENV `ASHA_RUNTIME_IO_COMMAND_DEFAULT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `CmdSettings.default_timeout`
- **CLI:** `--cmd-default-timeout`
- **Environment:** `ASHA_CMD_DEFAULT_TIMEOUT` (default namespace)
- **Refresh:** session reconstruction

### `CMD.DEFAULT_TTL`

Allowed age in seconds for successful results within one command-policy owner. 0 bypasses reuse/storage and invalidates that command's older result. Per-call TTLs override it. A fresh attempt invalidates the old result, even on failure.

**Default:**

```json
0.0
```

**Validation:** float; minimum 0.0.

**Values / validation:** finite nonnegative number.

- **Canonical name:** `RUNTIME.IO.COMMAND.DEFAULT_TTL` (CLI `--runtime-io-command-default-ttl`, ENV `ASHA_RUNTIME_IO_COMMAND_DEFAULT_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `CmdSettings.default_ttl`
- **CLI:** `--cmd-default-ttl`
- **Environment:** `ASHA_CMD_DEFAULT_TTL` (default namespace)
- **Refresh:** session reconstruction

### `CMD.CACHE_MAX_SIZE`

Maximum successful results retained per command-policy owner. LRU eviction counts entries, not bytes or active subprocess calls; no cross-owner reuse. Policy release allows its cache to be reclaimed. Not a Bluetooth device limit.

**Default:**

```json
256
```

**Validation:** int; minimum 1; maximum 100000.

**Values / validation:** integer; minimum 1; maximum 100000.

- **Canonical name:** `RUNTIME.IO.COMMAND.CACHE_MAX_SIZE` (CLI `--runtime-io-command-cache-max-size`, ENV `ASHA_RUNTIME_IO_COMMAND_CACHE_MAX_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `CmdSettings.cache_max_size`
- **CLI:** `--cmd-cache-max-size`
- **Environment:** `ASHA_CMD_CACHE_MAX_SIZE` (default namespace)
- **Refresh:** session reconstruction

### `CMD.MERGE_STDERR`

True merges stderr into captured command output; False discards stderr to DEVNULL (it is not returned separately). This can affect marker parsing and failure diagnostics.

**Default:**

```json
true
```

**Validation:** bool.

**Values / validation:** True / False.

- **Canonical name:** `RUNTIME.IO.COMMAND.MERGE_STDERR` (CLI `--runtime-io-command-merge-stderr`, ENV `ASHA_RUNTIME_IO_COMMAND_MERGE_STDERR`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `CmdSettings.merge_stderr`
- **CLI:** `--cmd-merge-stderr`
- **Environment:** `ASHA_CMD_MERGE_STDERR` (default namespace)
- **Refresh:** session reconstruction

### `CMD.ENCODING`

Text codec for the output of one-shot helper commands: cached commands, bluetoothctl connect and GATT scripts, controller busctl/gdbus, the CLI property reader, the --enable-bluetooth service/rfkill commands and the build revision check. Empty uses the locale's preferred encoding (the historical behavior). Not the persistent bluetoothctl child (PP.ENCODING), the scanner (SCAN.ENCODING) or ASHA output (PARSER.ENCODING).

**Default:**

```json
""
```

**Values / validation:** empty or a Python text codec name; session restart required.

- **Canonical name:** `RUNTIME.IO.COMMAND.ENCODING` (CLI `--runtime-io-command-encoding`, ENV `ASHA_RUNTIME_IO_COMMAND_ENCODING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--cmd-encoding`
- **Environment:** `ASHA_CMD_ENCODING`

### `CMD.DECODE_ERRORS`

Decoding error policy for the same helper-command output. strict (historical) makes undecodable output a command failure; ignore drops and replace substitutes bad bytes.

**Default:**

```json
"strict"
```

**Values / validation:** strict, ignore, replace, backslashreplace or surrogateescape; session restart required.

- **Canonical name:** `RUNTIME.IO.COMMAND.DECODE_ERRORS` (CLI `--runtime-io-command-decode-errors`, ENV `ASHA_RUNTIME_IO_COMMAND_DECODE_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--cmd-decode-errors`
- **Environment:** `ASHA_CMD_DECODE_ERRORS`


