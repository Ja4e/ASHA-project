# Bluetooth integration

How asha_manager talks to BlueZ. The implementation uses the **native
D-Bus API** via zbus — `bluetoothctl` is not involved in the
production path (the retired subprocess backend's settings remain
registered for compatibility only; see the transport note below).

## What is registered at startup

- **Object-manager monitoring**: InterfacesAdded / InterfacesRemoved /
  PropertiesChanged signals, plus a live re-read of the managed-object
  set on every property change (the same convergence the original
  used; immune to partial-signal ambiguity).
- **A BlueZ agent** (`DBUS.AGENT`): pairing requests are answered by
  our agent — it must register successfully
  (`DBUS.AGENT_PROCEED_ON_FAILURE` accepts only `false`).
- **An advertisement monitor** (`or_patterns`) for efficient
  discovery.
- **A GATT profile** with the ASHA service UUID (see
  [PROTOCOL.md](PROTOCOL.md)).
- **Discovery ownership**: exactly one discovery session, acquired
  eagerly at start.

## Connection path

```
DeviceAdded (name matches a configured list)
   → tracked as primary/secondary
DeviceReady (connected + services resolved — an edge)
   → admission (max connections, DFU filter, blacklist, duplicates)
   → cooldown gate / connection-delay pacing gate
   → pair gate (fail-closed; pairs first when needed)
   → Device1.Connect (per-call D-Bus timeout)
   → volume write, sink start, combiner evaluation
```

Failure at the end of a full attempt routes through the **failure
decision point**: `APP.REMOVE_ON_TIMEOUT` (direct backend removal),
the terminal "not available" classification, then the `REMOVAL.*`
policies (see [USER_GUIDE.md](USER_GUIDE.md)).

## Reconnection

- **Secondary devices**: optional reconnect workers with exponential
  backoff, dedup and supersession (a new start supersedes the old
  worker; stale successes are suppressed).
- **Primary device**: with session reconnect off (default) the session
  continues; with it on, the session restarts.
- **BlueZ restarts** are detected live (the name-owner watch); the
  manager re-enumerates and re-registers.

## Removal

`Device1.Remove` after a best-effort Disconnect — **idempotent**: an
already-absent device is a completed removal goal, never an error
(the same contract as the original backends). The removal policies
that trigger it are all default-off.

## D-Bus error handling

- Every call carries a per-command timeout (`DBUS.CALL_TIMEOUT`,
  `DBUS.CONNECT_TIMEOUT`, `DBUS.PAIR_TIMEOUT`).
- A timeout or missing reply on a GATT write or pairing leaves the
  outcome unknown; no automatic retry.
- UnknownObject (object gone) and the not-available marker classify a
  connect attempt terminally; other errors are transient failures.

## Verification

Bus-level behaviour (registrations, discovery, connect/disconnect,
GATT, pair gate, reconnect, removal idempotency, terminal
classification) is covered by integration tests against the mock
BlueZ D-Bus service. **No physical adapter or over-the-air session is
verified** — see [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md).


## Transport note

The application talks to BlueZ exclusively through the D-Bus API
(zbus). There is no `bluetoothctl` text-parsing mode: that backend
belonged to the retired Python entry. GATT readback, the pairing agent
(`Agent1`, fail-closed on unknown state) and the advertisement monitor
all ride the same D-Bus connection.

The L2CAP CoC reconnection inside the sink is a configurable ladder
(`max attempts, 0 = unlimited`); the original C++ reference had no
zero-credit recovery of any kind — its only transport rebuild was a
full device-level teardown on disconnect. This ladder is a deliberate
improvement, not a port.
