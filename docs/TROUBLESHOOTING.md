# Troubleshooting

Symptom-first diagnosis. **Confirmed** entries have verified causes
and fixes (reproduced in this project's test environment or backed by
the implementation); *diagnostic suggestions* are unverified hints.

Also see the configuration guide's symptom table in
[docs/config/RECOMMENDATIONS.md](config/RECOMMENDATIONS.md).

## Startup

**`Config error: …` and immediate exit**
Confirmed. The startup validator rejected one or more values and
listed every problem at once. Fix the named settings — no Bluetooth or
audio change has happened yet.

**`Another instance is already running.`**
Confirmed. The single-instance run lock is held. If no other instance
is running, the lock directory contains a stale state (for example
after a hard kill, or `$XDG_RUNTIME_DIR` not existing on your system):
pass `--lock-dir` pointing at a writable directory, or remove the
stale state in `/run/user/<uid>/asha_manager`.

**`Startup failed: Bluetooth manager startup failed: Failed to connect
to address unix:path=/var/run/dbus/system_bus_socket`**
Confirmed. There is no D-Bus system bus (typical in containers or
minimal systems). Start `dbus` and `bluetoothd`, or — only for tests —
point `ASHA_DBUS_ADDRESS` at a private bus.

**`ASHA executable not found (ASHA.TARGET_DIR / candidates)`**
Confirmed. The manager could not find the sink binary. Build
`asha-sink-app` (`cargo build --release`) and either put it on `PATH`
or set `ASHA.TARGET_DIR` / the environment override
`ASHA_ASHA_TARGET_DIR` to `target/release`. The application keeps
running without the sink; audio will not start.

## Bluetooth

**No devices are discovered**
*Diagnostic suggestion:* check the adapter is present and powered
(`bluetoothctl list` / `show`); check `bluetoothd` runs with GATT
support; check your device names match `APP.PRIMARY_DEVICES` /
`APP.SECONDARY_DEVICES` (substring match against the advertised
name). Devices already connected to another host will not appear as
connectable.

**Pairing problems / the device never connects**
Confirmed behaviour: with `BT.PAIR_BEFORE_CONNECT` (default on), an
unknown pairing state is **fail-closed** — the manager refuses to
connect rather than risk an undefined state. Pair once (manually, or
via `--manual-pairing`), or verify with the pairing gate's log lines.
`APP.PAIR_TRUST_ALL` (default on) auto-pairs anything whose name
matches your lists — see the security note in the README.

**GATT write failures**
A timeout or missing reply on a GATT write leaves the outcome
**unknown**; the application does not automatically repeat it. Retry
via the GUI's manual volume control or by reconnecting.

**ASHA connection failures / "not available" classification**
Confirmed behaviour: when a connect attempt ends with BlueZ reporting
the device object missing ("not available"), the attempt ends
terminally. Default behaviour is just the connect-failure cooldown;
`REMOVAL.ON_CONNECT_FAILURE` (off by default) additionally removes the
device from BlueZ and suppresses reconnection until restart.

## Audio

**No audio although devices are connected**
*Diagnostic suggestion:* check the sink started (the manager logs sink
lifecycle); check `pactl list short sinks` shows the ASHA sink; check
`AUDIO.TARGET1`/`TARGET2` names match exactly (combiner feature).

**Audio takes a long time to start the first time**
Confirmed behaviour on systems where `pactl` exists but no
PulseAudio/PipeWire server answers: each combiner command waits for
its per-command timeout (30 s per command by default). The sequence
runs on a background thread, so the application stays responsive;
either fix the audio server or disable the combiner
(`AUDIO.ENABLED=false`).

**Audio stream interruptions**
The packet-loss policy (`PL_*`) adjusts latency on loss spikes; the
sink's forwarding gate holds audio across ASHA stream recovery. If
interruptions persist, capture the sink's stdout protocol lines (see
`docs/stream_events_protocol.md`) and the manager log at
`APP.DEBUG=true`.

## GUI

**The window does not appear**
*Diagnostic suggestion:* is `GTK.ENABLED` on and `--no-gtk-ui` absent?
On minimal systems set `GSK_RENDERER=cairo` and `GDK_BACKEND=x11`.
The window can always be reopened with `SIGUSR2` or a second
invocation while the backend keeps running.

## Lock and process ownership

**A second invocation exits instead of reopening the GUI**
Confirmed. That is the single-instance design: the second invocation
signals the first and exits 0; the **first** instance opens the
window.

**Orphan processes after a crash**
The manager kills the sink child on shutdown (grace period then
kill). After a hard crash the child may survive; it exits by itself
when its input closes.

## Build failures

See [BUILDING.md](BUILDING.md#build-troubleshooting).
