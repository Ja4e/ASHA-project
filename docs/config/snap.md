# SNAP Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**7 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Diagnostic thread-role labels; no scheduling/ownership changes.

### `SNAP.THREAD_ROLE_MAP`

Opaque dictionary mapping exact Python thread names to diagnostic role descriptions. Keys inside this object are data, not separately registered configuration options; names/labels can be customized without changing scheduling.

**Default:**

```json
{
  "scanner-enumerate": "Bluetooth discovery: known-device enumeration poll",
  "scanner-scanline": "Bluetooth discovery: bluetoothctl scan-line parser",
  "async-loop": "shared asyncio event loop",
  "asha-reader": "ASHA subprocess output reader/health monitor",
  "MainThread": "process main thread"
}
```

**Values / validation:** dictionary.

- **Canonical name:** `DIAGNOSTICS.SNAPSHOT.THREAD_ROLE_MAP` (CLI `--diagnostics-snapshot-thread-role-map`, ENV `ASHA_DIAGNOSTICS_SNAPSHOT_THREAD_ROLE_MAP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--snap-thread-role-map`
- **Environment:** `ASHA_SNAP_THREAD_ROLE_MAP`

### `SNAP.GATT_SEQ_PREFIX`

Thread-name prefix recognized as an automatic per-device GATT sequence in snapshots; classification only, not the thread's creation name.

**Default:**

```json
"gatt-seq-"
```

**Values / validation:** string.

- **Canonical name:** `DIAGNOSTICS.SNAPSHOT.GATT_SEQ_PREFIX` (CLI `--diagnostics-snapshot-gatt-seq-prefix`, ENV `ASHA_DIAGNOSTICS_SNAPSHOT_GATT_SEQ_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--snap-gatt-seq-prefix`
- **Environment:** `ASHA_SNAP_GATT_SEQ_PREFIX`

### `SNAP.GATT_SEQ_ROLE`

Diagnostic label shown for thread names matching GATT_SEQ_PREFIX.

**Default:**

```json
"GATT state-change per-device poke sequence"
```

**Values / validation:** string.

- **Canonical name:** `DIAGNOSTICS.SNAPSHOT.GATT_SEQ_ROLE` (CLI `--diagnostics-snapshot-gatt-seq-role`, ENV `ASHA_DIAGNOSTICS_SNAPSHOT_GATT_SEQ_ROLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--snap-gatt-seq-role`
- **Environment:** `ASHA_SNAP_GATT_SEQ_ROLE`

### `SNAP.POOL_EXECUTOR_PREFIX`

Thread-name prefix recognized as an executor worker in snapshots; does not set worker count.

**Default:**

```json
"ThreadPoolExecutor"
```

**Values / validation:** string.

- **Canonical name:** `DIAGNOSTICS.SNAPSHOT.POOL_EXECUTOR_PREFIX` (CLI `--diagnostics-snapshot-pool-executor-prefix`, ENV `ASHA_DIAGNOSTICS_SNAPSHOT_POOL_EXECUTOR_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--snap-pool-executor-prefix`
- **Environment:** `ASHA_SNAP_POOL_EXECUTOR_PREFIX`

### `SNAP.POOL_EXECUTOR_ROLE`

Diagnostic role description for names matching POOL_EXECUTOR_PREFIX.

**Default:**

```json
"thread pool worker"
```

**Values / validation:** string.

- **Canonical name:** `DIAGNOSTICS.SNAPSHOT.POOL_EXECUTOR_ROLE` (CLI `--diagnostics-snapshot-pool-executor-role`, ENV `ASHA_DIAGNOSTICS_SNAPSHOT_POOL_EXECUTOR_ROLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--snap-pool-executor-role`
- **Environment:** `ASHA_SNAP_POOL_EXECUTOR_ROLE`

### `SNAP.EMPTY_NAME_ROLE`

Diagnostic label used when a thread has no usable name.

**Default:**

```json
"unknown"
```

**Values / validation:** string.

- **Canonical name:** `DIAGNOSTICS.SNAPSHOT.EMPTY_NAME_ROLE` (CLI `--diagnostics-snapshot-empty-name-role`, ENV `ASHA_DIAGNOSTICS_SNAPSHOT_EMPTY_NAME_ROLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--snap-empty-name-role`
- **Environment:** `ASHA_SNAP_EMPTY_NAME_ROLE`

### `SNAP.UNCLASSIFIED_ROLE`

Diagnostic fallback label when no exact-name/prefix rule matches.

**Default:**

```json
"unclassified"
```

**Values / validation:** string.

- **Canonical name:** `DIAGNOSTICS.SNAPSHOT.UNCLASSIFIED_ROLE` (CLI `--diagnostics-snapshot-unclassified-role`, ENV `ASHA_DIAGNOSTICS_SNAPSHOT_UNCLASSIFIED_ROLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--snap-unclassified-role`
- **Environment:** `ASHA_SNAP_UNCLASSIFIED_ROLE`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


