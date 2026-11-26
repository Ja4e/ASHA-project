# Architecture

The system as it exists today: a Rust workspace, one manager process,
one sink child process, GTK4 in-process. The subsystem details live in
the per-topic documents ([AUDIO_PIPELINE.md](AUDIO_PIPELINE.md),
[BLUEZ.md](BLUEZ.md), [PROTOCOL.md](PROTOCOL.md)); this page is the
map of the current code.

## Workspace and crate responsibilities

```
asha-manager (asha-app)
 ├── coordinator      pure decision core: connect/reconnect/removal/cooldown/pacing
 ├── app.rs           the main loop, wiring, event pump, sink recovery
 ├── cli.rs           the argument parser (hand-written specs + one flag per setting)
 ├── config.rs        config bootstrap (file + CLI + ENV merge)
 ├── logging.rs       the level-filtered tagged logger
 ├── sink.rs          the sink process manager (spawn, recovery, stdout protocol)
 ├── persistence.rs   volumes/latencies state
 └── lock.rs          single-instance run lock + stale-state policy

asha-bluetooth        BlueZ over native D-Bus (zbus)
 ├── manager.rs       the BluetoothManager facade + terminal not-available register
 ├── monitor.rs       the signal loop (InterfacesAdded/Removed, PropertiesChanged)
 ├── resolver.rs      MAC → object path resolution (cached, re-resolved on miss)
 ├── gatt.rs          characteristic discovery, reads/writes (per-call timeouts)
 ├── pairing.rs       the fail-closed pair-before-connect gate
 ├── reconnect.rs     secondary reconnect workers (backoff, supersession)
 └── advertise/agent/adv_monitor   the BlueZ registrations

asha-config           the generated settings registry (677 settings) + loader/validator
asha-audio            the pactl combiner state machine + packet-loss policy
asha-sink(-app)       the PipeWire sink: pw-cli style loop, ASHA frame pacing
asha-g722             the G.722 codec (byte-exact vs the C/Python reference)
asha-protocol         ASHA frame construction, volume trigger bytes
asha-gui              the GTK4 window (latency, manual volume)
asha-hardware         hardware profile helpers
asha-core             shared primitives
asha-mock-bluez       the D-Bus mock used by every test tier
```

## Application lifecycle

1. **Bootstrap** — config load and full validation; CLI/ENV merge with
   the file (env > flag > file > default); the single-instance lock.
2. **Manager start** — the BlueZ connection (system bus, or the
   `ASHA_DBUS_ADDRESS` test hook), the monitor's signal loop, agent /
   advertisement-monitor / GATT-profile registrations, discovery
   ownership.
3. **Main loop** — event pump (monitor events → coordinator decisions
   → actions), the sink recovery poll, the deferred-connection retry
   pass, the combiner monitor, GUI reopen handling, restart/shutdown
   requests.
4. **Shutdown** — SIGTERM/SIGINT: combiner stop, sink grace+kill,
   removal policies' ON_EXIT hook, Bluetooth teardown, lock flush.

## The decision core

`coordinator.rs` is deliberately pure: a `CoordinatorDeps` trait
(connect, set_trusted, write_volume, sinks, combiner, reconnect,
terminal classification, restart/shutdown) injected by `app.rs`. Every
policy — admission (primary/secondary, max connections, DFU filter,
blacklist), cooldown, connection-delay pacing, removal policies,
combiner evaluation — is a unit-testable decision on events
(DeviceAdded/Ready/Disconnected/Removed), not on the bus.

## Bluetooth path

Discovery events and property changes converge in the monitor (the
signal handler re-reads the managed-object set, like the original);
readiness is an edge (connected **and** services-resolved, re-armed on
disconnect). Connections go through the pair gate (fail-closed) and
then `Device1.Connect` with a per-call timeout. A failed full attempt
routes through the failure decision point: `APP.REMOVE_ON_TIMEOUT`'s
direct removal, the terminal "not available" classification
(`BTP.DEVICE_NOT_AVAILABLE_MARKER` — the same text the original
matched — or the D-Bus UnknownObject forms), then the `REMOVAL.*`
policies; a transient failure never enters the intentional-removal
register through the permanent path.

## Audio path

The sink child (`asha-sink-app`) implements the PipeWire client: the
manager feeds it nothing — it discovers its device through the manager
and streams via the ASHA GATT notifications it subscribes to; the
manager owns its lifetime and parses its stdout protocol (stream
events, packet-loss lines — see
[stream_events_protocol.md](stream_events_protocol.md)). The optional
combiner builds a null-sink + loopback topology via `pactl` with
per-side latency; its start sequence runs on a dedicated thread (the
original submitted it to an audio-start executor). The packet-loss
policy adjusts latency from the sink's loss reports.

## Configuration system

One generated registry (`asha-config/src/registry.json`) is the source
of truth: defaults, types, aliases (legacy names still accepted with a
startup warning), env names (`ASHA_<SECTION>_<KEY>`), and one CLI flag
per setting. The loader implements the tier precedence and a
start-time validator that reports every problem at once. The wiki and
`config.example.json` are generated/validated from the same registry.

## Process and lock management

One manager process; the run lock (pid + state file in
`/run/user/<uid>/asha_manager` by default) makes second invocations
signal-reopen-and-exit-0 instead of racing. The manager is the sole
owner of the sink child. GUI reopen (`SIGUSR2` or second invocation)
is handled by the first instance.

## Logging and diagnostics

`logging.rs` produces the `HH:MM:SS [LEVEL] [TAG] message` format
(level from `APP.DEBUG`/`LOGGING.LEVELS.DEBUG`); subsystem tags
(`ASHA`, `COORD`, `DELAY`, `REMOVAL`, `SINK`, `CONNECT-COOLDOWN`, …)
appear in the automated tests' log assertions. The sink's stdout
protocol is the second diagnostic channel.

## Error handling

- Startup: validate-everything-then-fail (never a partial start).
- Bluetooth calls: per-call D-Bus timeouts; a timeout on a GATT write
  or pairing leaves the outcome unknown and is not retried.
- The pair gate is fail-closed on unknown pairing state.
- Removal policies never fail the caller; a failed backend removal
  leaves the device unregistered and logs a warning.
- Shutdown paths tolerate partial failures; every join is bounded.
