# PROCESS Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**4 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Two user-approved compatibility names for existing wait budgets (`PROCESS.SCAN_WAIT_TIMEOUT`, `PROCESS.FORCE_KILL_TIMEOUT`). `PROCESS.REAP_MAX_ITER` and `PROCESS.REAP_SLEEP` remain reserved/unwired; no consumers invented.

### `PROCESS.REAP_MAX_ITER`

RESERVED/UNWIRED: no corresponding iteration-based reap loop consumes this setting. Existing process waits have their own budgets.

**Default:**

```json
50
```

**Values / validation:** integer.

- **Canonical name:** `RUNTIME.CLEANUP.REAP_MAX_ITER` (CLI `--runtime-cleanup-reap-max-iter`, ENV `ASHA_RUNTIME_CLEANUP_REAP_MAX_ITER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--process-reap-max-iter`
- **Environment:** `ASHA_PROCESS_REAP_MAX_ITER`

### `PROCESS.REAP_SLEEP`

RESERVED/UNWIRED: no corresponding reap-loop sleep consumes this value; not an alias for ASHA.KILL_POLL_INTERVAL.

**Default:**

```json
0.01
```

**Values / validation:** number.

- **Canonical name:** `RUNTIME.CLEANUP.REAP_SLEEP` (CLI `--runtime-cleanup-reap-sleep`, ENV `ASHA_RUNTIME_CLEANUP_REAP_SLEEP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--process-reap-sleep`
- **Environment:** `ASHA_PROCESS_REAP_SLEEP`

### `PROCESS.FORCE_KILL_TIMEOUT`

User-approved compatibility name for ASHA.POST_SIGKILL_WAIT_TIMEOUT. Existing ASHA post-kill/final-reap wait budget (including failed-start cleanup), not a delay before killing or a global cleanup deadline. Cross-name ENV > CLI > JSON > defaults; ASHA wins same-tier ties. Frozen cleanup snapshot; session reconstruction required. Does not change signals, escalation order, scanner waits or deferred reap algorithms.

**Default:**

```json
2.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX (validated with the ASHA.POST_SIGKILL_WAIT_TIMEOUT domain).

- **Canonical name:** `ASHA.SINK.LIFECYCLE.POST_SIGKILL_WAIT_TIMEOUT` (CLI `--asha-sink-lifecycle-post-sigkill-wait-timeout`, ENV `ASHA_ASHA_SINK_LIFECYCLE_POST_SIGKILL_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--process-force-kill-timeout`
- **Environment:** `ASHA_PROCESS_FORCE_KILL_TIMEOUT`

### `PROCESS.SCAN_WAIT_TIMEOUT`

User-approved compatibility name for APP.SCANNER_PROC_WAIT_TIMEOUT. Explicit values feed the existing scan-child termination AND post-kill waits, not joins. Cross-name ENV > CLI > JSON; APP wins same-tier ties. With neither explicitly set, effective default is canonical APP's 2 seconds. Retained 5 below is historical catalog metadata, not an additional/default timer. Frozen scanner policy; new session required.

User-approved compatibility name for APP.SCANNER_PROC_WAIT_TIMEOUT. Explicit values feed both existing scan-child waits, not thread joins. Effective default is canonical 2 seconds; registered 5 below is historical metadata only.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX (validated with the APP.SCANNER_PROC_WAIT_TIMEOUT domain).

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.SCANNER_PROC_WAIT_TIMEOUT` (CLI `--bluetooth-discovery-scan-scanner-proc-wait-timeout`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_SCANNER_PROC_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--process-scan-wait-timeout`
- **Environment:** `ASHA_PROCESS_SCAN_WAIT_TIMEOUT`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


