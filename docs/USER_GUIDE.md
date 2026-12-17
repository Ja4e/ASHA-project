# User guide

How to run asha_manager day to day. Everything described here is
behaviour implemented and covered by the automated (mock-based) tests;
where a behaviour has only been exercised against mocks, that is said
explicitly.

## Starting the application

```bash
asha-manager --gtk-ui --use-dbus
```

On first launch there is no config file yet: ASHA Manager creates a
minimal valid config at `~/.config/asha_manager/config.json` (private
parent directories `0700`, config file `0600`, atomic non-overwriting
creation). Existing or malformed files are never replaced; malformed
files still produce a `Config error:` and exit with the config-error
code. Startup diagnostics state the checked path, whether a default was
generated, the next action, and the GTK setup command
(`asha-manager --gtk-ui`).

Startup order: load/validate or generate the config (all problems
reported at once, before any Bluetooth or audio change) → acquire the
single instance run lock → start the BlueZ D-Bus manager (discovery,
agent, advertisement monitor, GATT profile) → decide about the GUI.

If another instance is already running you get
`Another instance is already running.` — see
[TROUBLESHOOTING.md](TROUBLESHOOTING.md).

## First-run GUI setup

With no configured devices the GTK window opens a setup view in the
same process and backend:

- It explains what is being searched for: Bluetooth LE hearing aids
  advertising the ASHA service (UUID FDF0) or exposing the five ASHA
  GATT characteristics. Non-ASHA Bluetooth devices are ignored.
- **Start Discovery / Stop Discovery / Retry Discovery** control the
  manager's single event-driven discovery session. Candidate rows show
  the display name (falling back to the Bluetooth address for unnamed
  devices), the address, verification state (ASHA advertisement is
  marked unverified; GATT-verified is marked verified), RSSI/battery
  when available, and a role selector: Left (primary), Right
  (secondary), or Monaural (single aid).
- If nothing appears, the view explains what to check (hearing aids in
  pairing mode, powered adapter, proximity) and offers **Diagnostics**
  (the same read-only report as `--diagnose`).
- **Review and continue** opens an explicit confirmation panel naming
  the selected aids/roles. Nothing is paired or saved before **Confirm
  and pair** is pressed. Confirmation pairs each selected aid through
  the shared bounded manual-pairing workflow (one attempt per address,
  fail-closed on unknown outcome, actual-connected confirmation; no
  separate pairing mechanism), saves the selected identities to the
  canonical nested `APP.SESSION.DEVICES.PRIMARY_DEVICES` /
  `SECONDARY_DEVICES` keys, updates the live coordinator filters, and
  transitions to the normal management grid in the same window.

`--manual-pairing` uses the same workflow for configured-device
connection dispatch: one bounded Pair/Connect submission per address
per session, with the same fail-closed and actual-connected checks.

## Device discovery and connection

1. BlueZ reports discovered devices; the manager matches the
   **advertised names** (case-sensitive substring) or exact MAC
   addresses against the configured device lists
   (`APP.SESSION.DEVICES.PRIMARY_DEVICES` /
   `SECONDARY_DEVICES`, with legacy `APP.PRIMARY_DEVICES` /
   `APP.SECONDARY_DEVICES` accepted as aliases).
2. A matched device is classified primary or secondary, tracked, and
   connected when it becomes **ready** (connected + services resolved)
   — one connection decision per readiness edge.
3. With `BT.PAIR_BEFORE_CONNECT` (default false) pairing happens behind
   a fail-closed gate when enabled; with `--manual-pairing` /
   `APP.MANUAL_PAIRING` the shared manual workflow owns the pairing
   decision instead, preserving one attempt per MAC and fail-closed
   unknown handling. ASHA identity verification remains the GATT
   `ReadOnlyProperties` read at readiness; an advertisement is never
   treated as a verified identity.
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
- With no configured aids the window opens the first-run setup view;
  configured sessions open the normal management grid (per-side
  **latency Apply/Reset** and **manual GATT volume**; Apply/Reset are
  the one setting group applied live). Both use the same window and
  backend.
- **Closing the window (window manager close) keeps the background
  session running.** The window is destroyed; discovery/connection and
  audio continue. **Reopening:** start a second `asha-manager`
  invocation (or send the configured reopen signal, `SIGUSR1` by
  default via `LOCK.GUI_REOPEN_SIGNAL`). Simultaneous reopen requests
  are handled: both invocations exit 0, the window opens once, nothing
  crashes.
- **Explicit Quit is orderly full shutdown:** the window/setup page
  provides **Quit ASHA Manager**; `SIGTERM`/`SIGINT` take the same
  path. Shutdown stops discovery and worker threads, releases the
  BlueZ/D-Bus registrations (agent, advertisement, GATT profile,
  advertisement monitor), stops or detaches the sink per
  `ASHA.PERSIST_ON_EXIT`, joins the GUI thread, and releases the
  single-instance lock.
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
