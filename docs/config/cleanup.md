# CLEANUP Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**2 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Stale-process cleanup: the pre-launch sweep of existing sink processes and the previous-instance signal during lock acquisition (see also [LOCK](lock.md)).

### `CLEANUP.SIGNAL`

Stale-process cleanup signal, normally SIGTERM: sent once to each existing same-user sink found before a new launch, and to a previous application instance that passes every lock identity guard. Separate from the owned-session SHUTDOWN/TERMINATE/FORCE_KILL signals. Resolved once per owner; unknown, empty or numeric names are rejected before effects (they previously fell back to SIGTERM). A delivered signal is not proof of exit.

**Default:**

```json
"SIGTERM"
```

**Values / validation:** case-insensitive signal.Signals name (aliases such as SIGIOT allowed).

- **Canonical name:** `RUNTIME.CLEANUP.SIGNAL` (CLI `--runtime-cleanup-signal`, ENV `ASHA_RUNTIME_CLEANUP_SIGNAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--cleanup-signal`
- **Environment:** `ASHA_CLEANUP_SIGNAL`

### `CLEANUP.PROC_NAME`

Exact psutil process name that also receives CLEANUP.SIGNAL in the pre-launch sweep (same real UID only, never this application). The sweep runs only after a process executing the sink binary itself was found; exit is then confirmed by binary identity only. Empty disables name matching. An overly broad name can target unrelated processes.

**Default:**

```json
"asha_pipewire_sink"
```

**Values / validation:** string without NUL.

- **Canonical name:** `RUNTIME.CLEANUP.PROC_NAME` (CLI `--runtime-cleanup-proc-name`, ENV `ASHA_RUNTIME_CLEANUP_PROC_NAME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--cleanup-proc-name`
- **Environment:** `ASHA_CLEANUP_PROC_NAME`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


