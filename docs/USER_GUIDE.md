# User guide

How to run asha_manager day to day. Everything described here is
behaviour implemented and covered by the automated (mock-based) tests;
where a behaviour has only been exercised against mocks, that is said
explicitly.

## Starting the application

```bash
asha-manager --config ~/.config/asha_manager/config.json --use-dbus
```

Startup order: load and validate the config (all problems reported at
once, before any Bluetooth or audio change) → acquire the single
instance run lock → start the BlueZ D-Bus manager (discovery,
agent, advertisement monitor, GATT profile) → decide about the GUI.

If another instance is already running you get
`Another instance is already running.` — see
[TROUBLESHOOTING.md](TROUBLESHOOTING.md).

## Device discovery and connection

1. BlueZ reports discovered devices; the manager matches the
   **advertised names** against `APP.PRIMARY_DEVICES` and
   `APP.SECONDARY_DEVICES` (substring semantics).
2. A matched device is classified primary or secondary, tracked, and
   connected when it becomes **ready** (connected + services resolved)
   — one connection decision per readiness edge.
3. With `BT.PAIR_BEFORE_CONNECT` (the default), pairing happens
   behind a fail-closed gate: unknown pairing state never leads to a
   connect; the device is paired first and only then connected.
4. After the first successful connect, GATT volume is applied (the
   volume trigger byte protocol) and the ASHA sink process starts.

A full attempt that fails routes through the failure decision point:
`APP.REMOVE_ON_TIMEOUT` (default off) can remove the device from BlueZ
directly, the connect-failure cooldown cools the device down for
`APP.CONNECT_FAILURE_COOLDOWN` seconds, and the `REMOVAL.*` policies
(`ON_CONNECT_FAILURE`, `ON_RETRY_EXHAUSTED`, all default off) can
permanently remove it and suppress rediscovery until restart.

## GUI behaviour

- The GTK4 window starts with the application when `GTK.ENABLED` is on
  and a display is available. `--no-gtk-ui` runs fully headless.
- The window offers per-side **latency Apply/Reset** and **manual GATT
  volume**; Apply/Reset are the one setting group applied live.
- **Closing the window does not stop the backend.** The audio session
  keeps running.
- **Reopening:** start a second `asha-manager` invocation, or send
  `SIGUSR2` to the running process. Simultaneous reopen requests are
  handled: both invocations exit 0, the window opens once, nothing
  crashes.
- A shutdown arriving while the window is reopening still exits
  cleanly with no orphan window.

These lifecycle paths (open, close, reopen, simultaneous reopen,
shutdown-during-reopen) are covered by automated GUI tests under Xvfb.

## Audio: sink, combiner, latency

- The manager starts `asha-sink-app` (see the discovery rules in
  [BUILDING.md](BUILDING.md#binary-locations-and-sink-discovery)) as a
  child process and owns its lifetime.
- With `AUDIO.ENABLED`, `pactl` null sinks and loopbacks
  combine both hearing aids into one output, with per-output latency
  (`AUDIO.LAT1`/`AUDIO.LAT2`).
- The packet-loss policy can step the latency up/down based on the
  sink's reported packet loss (`PL_*` settings).
- If the sink dies while a device is connected, the recovery poll
  restarts it.

## Recovery behaviour

| Event | Behaviour (defaults) |
| --- | --- |
| Secondary device disconnects | `RECONN.SECONDARY_ENABLED` (default off): when on, a reconnect worker retries with exponential backoff. |
| Primary device disconnects | With session reconnect off (default): the session **continues** without self-exit. With reconnect on: the application restarts the session. |
| Sink process dies | restarted by the recovery poll while a connection needs it. |
| BlueZ restarts | detected live; the manager re-enumerates and re-registers. |
| Stream forwarding interruption | the sink's forwarding gate holds audio across ASHA stream recovery (see `docs/forwarding_hold.md`). |
| Device object vanished from BlueZ | the failed connect is classified (the "not available" marker); with `REMOVAL.ON_CONNECT_FAILURE` on, the device is removed and not reconnected until restart. |

All of the above is verified against the mock BlueZ bus, not against
physical devices.

## Volume behaviour

- On connect, the configured GATT volume byte is written
  (`GATT.VOLUME_VALUE`).
- The GUI's manual volume control writes the same characteristic.
- `PERSIST.VOLUMES_ENABLED` remembers per-device volume across sessions.

## Configuration changes

Nearly all settings are **startup-only**. Change the file, stop
(`SIGTERM`/`SIGINT`), start again. The GTK latency Apply/Reset
controls are the live exception. See
[CONFIGURATION.md](CONFIGURATION.md).

## Shutdown

`SIGTERM` or `SIGINT` (or closing the GUI's window does **not** do
it): the manager stops the combiner and sink (grace period then kill
per `ASHA.SHUTDOWN_*`), tears down the Bluetooth registrations,
flushes the run lock, and exits `0`. A removal policy `ON_EXIT`
(default off) can remove devices from BlueZ at shutdown before the
backend teardown.
