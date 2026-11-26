# PERSIST Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**3 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Save/restoration gates; process survival uses ASHA.PERSIST_ON_EXIT.

### `PERSIST.VOLUMES_ENABLED`

True saves/restores per-device remembered volumes through lock-state persistence; False disables that persistence. Does not forbid explicit in-session manual writes. Since this also gates the manager-side volume persistence: The last CONFIRMED volume write (GTK manual or the post-connect GATT write) is saved as ASHA.SINK_VOLUME at its canonical path (the latency save's atomic machinery) and restored as the next session's startup volume — the sink spawn's --volume, the post-connect re-assert and the persistence baseline all seed from it. An unchanged value never rewrites the file.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `PERSISTENCE.SAVE.VOLUMES_ENABLED` (CLI `--persistence-save-volumes-enabled`, ENV `ASHA_PERSISTENCE_SAVE_VOLUMES_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--persist-volumes-enabled`
- **Environment:** `ASHA_PERSIST_VOLUMES_ENABLED`

### `PERSIST.LATENCIES_ENABLED`

True allows latency save/restoration through existing state/config paths; False gates them, including explicit/final JSON saves. Valid saved state may replace resolved startup latency; invalid/missing state does not.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `PERSISTENCE.SAVE.LATENCIES_ENABLED` (CLI `--persistence-save-latencies-enabled`, ENV `ASHA_PERSISTENCE_SAVE_LATENCIES_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--persist-latencies-enabled`
- **Environment:** `ASHA_PERSIST_LATENCIES_ENABLED`

### `PERSIST.CONFIG_LOCK`

True uses the config-save.lock/flock protocol; False skips that lock-file acquisition only. Atomic replace/fsync remain; no transaction spans audio, session overlay and JSON.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `PERSISTENCE.SAVE.CONFIG_LOCK` (CLI `--persistence-save-config-lock`, ENV `ASHA_PERSISTENCE_SAVE_CONFIG_LOCK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--persist-config-lock`
- **Environment:** `ASHA_PERSIST_CONFIG_LOCK`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


