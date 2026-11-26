# LOCK Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**18 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Single-instance ownership and persisted lock-state; separate from config JSON.

### `LOCK.CLEANUP_COMMAND_TIMEOUT`

Seconds per leftover audio-module unload; timeout is unconfirmed and is not retried.

**Default:**

```json
10.0
```

**Values / validation:** finite seconds >= 0.001; session restart required.

- **Canonical name:** `RUNTIME.LOCK.CLEANUP_COMMAND_TIMEOUT` (CLI `--runtime-lock-cleanup-command-timeout`, ENV `ASHA_RUNTIME_LOCK_CLEANUP_COMMAND_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-cleanup-command-timeout`
- **Environment:** `ASHA_LOCK_CLEANUP_COMMAND_TIMEOUT`

### `LOCK.DIR`

Directory for the lock and state files; '{uid}' in the value expands to the numeric UID once at startup (alongside '~' expansion), so the registered default is the same text for every user and generated configuration artifacts stay environment-independent. A relative path is relative to the working directory. Bootstrap creates it (makedirs, before the lock manager exists); use a writable private directory, not a shared world-writable path.

**Default:**

```json
"/run/user/{uid}/asha_manager"
```

**Values / validation:** nonempty path without NUL; session restart required.

- **Canonical name:** `RUNTIME.LOCK.DIR` (CLI `--runtime-lock-dir`, ENV `ASHA_RUNTIME_LOCK_DIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-dir`
- **Environment:** `ASHA_LOCK_DIR`

### `LOCK.FILE`

Lock filename joined to LOCK.DIR; flock on it enforces single-instance ownership. Changing it can permit a separate instance, so coordinate all launchers. An absolute name replaces LOCK.DIR; a name with directory parts needs an existing directory. Must differ from LOCK.STATE_FILE and from the state writer's temporary file.

**Default:**

```json
"process.lock"
```

**Values / validation:** file name without NUL whose final component is not empty, '.' or '..'; session restart required.

- **Canonical name:** `RUNTIME.LOCK.FILE` (CLI `--runtime-lock-file`, ENV `ASHA_RUNTIME_LOCK_FILE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-file`
- **Environment:** `ASHA_LOCK_FILE`

### `LOCK.STATE_FILE`

State JSON filename joined to LOCK.DIR; stores PID/start identity, module IDs, remembered volumes and latencies, replaced atomically through STATE_FILE + LOCK.STATE_TMP_SUFFIX. Not the installed config file.

**Default:**

```json
"process.state"
```

**Values / validation:** file name without NUL whose final component is not empty, '.' or '..', different from LOCK.FILE; session restart required.

- **Canonical name:** `RUNTIME.LOCK.STATE_FILE` (CLI `--runtime-lock-state-file`, ENV `ASHA_RUNTIME_LOCK_STATE_FILE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-state-file`
- **Environment:** `ASHA_LOCK_STATE_FILE`

### `LOCK.PERMS`

Octal text parsed with int(text, 8), e.g. '0o600', '600' or '0600': the mode for creating the lock file (the umask applies) and the exact chmod of the state file. Text that cannot be parsed uses FALLBACK_PERMS and logs a warning; a parsed mode must keep owner read/write. Do not expose private process state.

**Default:**

```json
"0o600"
```

**Values / validation:** octal string for a mode 0..0o777 that includes 0o600; session restart required.

- **Canonical name:** `RUNTIME.LOCK.PERMS` (CLI `--runtime-lock-perms`, ENV `ASHA_RUNTIME_LOCK_PERMS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-perms`
- **Environment:** `ASHA_LOCK_PERMS`

### `LOCK.FLUSH_DELAY`

Idle condition-wait timeout and sleep after a failed state write; numeric wrapper sampled once per lock manager. Notification can wake the wait early; this is not a guaranteed write-coalescing delay or config-save cooldown.

Seconds of delay for coalescing dirty lock-state writes; numeric wrapper sampled by the lock manager. Separate from automatic config-save cooldown.

**Default:**

```json
"random:0.05,0.2"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `RUNTIME.LOCK.FLUSH_DELAY` (CLI `--runtime-lock-flush-delay`, ENV `ASHA_RUNTIME_LOCK_FLUSH_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-flush-delay`
- **Environment:** `ASHA_LOCK_FLUSH_DELAY`

### `LOCK.VERSION`

Version text recorded in lock-state metadata; not an application feature switch or migration engine.

**Default:**

```json
"3.0"
```

**Values / validation:** string.

- **Canonical name:** `RUNTIME.LOCK.VERSION` (CLI `--runtime-lock-version`, ENV `ASHA_RUNTIME_LOCK_VERSION`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-version`
- **Environment:** `ASHA_LOCK_VERSION`

### `LOCK.MARK_RESTART_FLAG`

True allows marking restart state before restart handoff; False skips that flag update. Does not disable lock ownership itself.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `RUNTIME.LOCK.MARK_RESTART_FLAG` (CLI `--runtime-lock-mark-restart-flag`, ENV `ASHA_RUNTIME_LOCK_MARK_RESTART_FLAG`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-mark-restart-flag`
- **Environment:** `ASHA_LOCK_MARK_RESTART_FLAG`

### `LOCK.REMOVE_ON_EXIT`

True removes the lock file on release and removes state only when that release also requests remove_state=True; restart handoff can retain state. False keeps these files. File existence is not a held flock.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `RUNTIME.LOCK.REMOVE_ON_EXIT` (CLI `--runtime-lock-remove-on-exit`, ENV `ASHA_RUNTIME_LOCK_REMOVE_ON_EXIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-remove-on-exit`
- **Environment:** `ASHA_LOCK_REMOVE_ON_EXIT`

### `LOCK.FALLBACK_PERMS`

Integer mode used if PERMS cannot be parsed; 0o600 in Python is 384 in JSON. Fallback permissions, not a retry policy.

**Default:**

```json
384
```

**Values / validation:** integer 0..511 (0o777) that keeps owner read/write (0o600); session restart required.

- **Canonical name:** `RUNTIME.LOCK.FALLBACK_PERMS` (CLI `--runtime-lock-fallback-perms`, ENV `ASHA_RUNTIME_LOCK_FALLBACK_PERMS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-fallback-perms`
- **Environment:** `ASHA_LOCK_FALLBACK_PERMS`

### `LOCK.DIR_PERMS`

Integer mode applied with chmod to LOCK.DIR at every start, also when the directory already exists; chmod errors (e.g. another owner) are ignored and intermediate directories keep the default mode. 0o700 in Python is 448 in JSON.

**Default:**

```json
448
```

**Values / validation:** integer 0..511 (0o777) that keeps owner read/write/search (0o700); session restart required.

- **Canonical name:** `RUNTIME.LOCK.DIR_PERMS` (CLI `--runtime-lock-dir-perms`, ENV `ASHA_RUNTIME_LOCK_DIR_PERMS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-dir-perms`
- **Environment:** `ASHA_LOCK_DIR_PERMS`

### `LOCK.PID_REUSE_THRESHOLD`

Seconds of tolerance when comparing the saved start time with a live PID's creation time to detect PID reuse, before a previous instance may receive CLEANUP.SIGNAL. The saved time is taken at lock-manager construction, after interpreter start, so a smaller value can refuse a genuine stale owner.

**Default:**

```json
1.0
```

**Values / validation:** finite number >= 0 (negative values used to refuse every signal).

- **Canonical name:** `RUNTIME.LOCK.PID_REUSE_THRESHOLD` (CLI `--runtime-lock-pid-reuse-threshold`, ENV `ASHA_RUNTIME_LOCK_PID_REUSE_THRESHOLD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-pid-reuse-threshold`
- **Environment:** `ASHA_LOCK_PID_REUSE_THRESHOLD`

### `LOCK.FLUSH_THREAD_JOIN_TIMEOUT`

Seconds to wait for the lock-state flush thread during release; bounded wait does not prove every producer has stopped.

**Default:**

```json
2.0
```

**Values / validation:** number; minimum 0.1; maximum 60.0.

- **Canonical name:** `RUNTIME.LOCK.FLUSH_THREAD_JOIN_TIMEOUT` (CLI `--runtime-lock-flush-thread-join-timeout`, ENV `ASHA_RUNTIME_LOCK_FLUSH_THREAD_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-flush-thread-join-timeout`
- **Environment:** `ASHA_LOCK_FLUSH_THREAD_JOIN_TIMEOUT`

### `LOCK.STATE_TMP_SUFFIX`

Suffix for the temporary state file used before atomic replacement; nonempty suffix without path separators/NUL. Empty uses .tmp.

**Default:**

```json
".tmp"
```

**Values / validation:** string.

- **Canonical name:** `RUNTIME.LOCK.STATE_TMP_SUFFIX` (CLI `--runtime-lock-state-tmp-suffix`, ENV `ASHA_RUNTIME_LOCK_STATE_TMP_SUFFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-state-tmp-suffix`
- **Environment:** `ASHA_LOCK_STATE_TMP_SUFFIX`

### `LOCK.GUI_REOPEN_SIGNAL`

Python signal-module name sent to a lock-holding instance to request GUI reopening. Supports available SIGUSR1/SIGUSR2 only; shutdown and uncatchable signals reject. All cooperating instances must use the same setting.

Python signal-module name sent to a lock-holding instance to request GUI reopening, normally SIGUSR1. Must exist and match the installed handler; not a Bluetooth reconnect. A second GUI invocation that delivers this signal exits 0 (the original Python semantics); APP.EXIT_CODE_LOCK_FAILED applies only when no signal could be sent.

**Default:**

```json
"SIGUSR1"
```

**Values / validation:** string.

- **Canonical name:** `RUNTIME.LOCK.GUI_REOPEN_SIGNAL` (CLI `--runtime-lock-gui-reopen-signal`, ENV `ASHA_RUNTIME_LOCK_GUI_REOPEN_SIGNAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-gui-reopen-signal`
- **Environment:** `ASHA_LOCK_GUI_REOPEN_SIGNAL`

### `LOCK.OWNER_CMDLINE_MARKERS`

Substrings of a command-line argument that identify a previous instance of this application; a recorded lock owner is signalled only if some argument contains one of these or ends with one of OWNER_CMDLINE_SUFFIXES (besides the PID-reuse and executable guards). Empty lists on both keys mean the owner is never signalled.

**Default:**

```json
[
  "asha_manager"
]
```

**Values / validation:** list of nonempty NUL-free strings; session restart required.

- **Canonical name:** `RUNTIME.LOCK.OWNER_CMDLINE_MARKERS` (CLI `--runtime-lock-owner-cmdline-markers`, ENV `ASHA_RUNTIME_LOCK_OWNER_CMDLINE_MARKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-owner-cmdline-markers`
- **Environment:** `ASHA_LOCK_OWNER_CMDLINE_MARKERS`

### `LOCK.OWNER_CMDLINE_SUFFIXES`

Command-line argument endings that identify a previous instance (see OWNER_CMDLINE_MARKERS), e.g. a `python -m` entry point.

**Default:**

```json
[
  "__main__.py"
]
```

**Values / validation:** list of nonempty NUL-free strings; session restart required.

- **Canonical name:** `RUNTIME.LOCK.OWNER_CMDLINE_SUFFIXES` (CLI `--runtime-lock-owner-cmdline-suffixes`, ENV `ASHA_RUNTIME_LOCK_OWNER_CMDLINE_SUFFIXES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-owner-cmdline-suffixes`
- **Environment:** `ASHA_LOCK_OWNER_CMDLINE_SUFFIXES`

### `LOCK.STATE_ENCODING`

Text codec for reading and writing the lock-state JSON file. The written JSON is ASCII-escaped, so any ASCII-compatible codec reads it back.

**Default:**

```json
"utf-8"
```

**Values / validation:** Python text codec name that encodes ASCII unchanged; session restart required.

- **Canonical name:** `RUNTIME.LOCK.STATE_ENCODING` (CLI `--runtime-lock-state-encoding`, ENV `ASHA_RUNTIME_LOCK_STATE_ENCODING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--lock-state-encoding`
- **Environment:** `ASHA_LOCK_STATE_ENCODING`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


