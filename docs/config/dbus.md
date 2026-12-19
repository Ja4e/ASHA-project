# DBUS Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**76 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Native transport, Agent1, budgets, observer and wire identifiers.

### `DBUS.TRACE`

Trace gate string: empty/unrecognized -> DEBUG-level trace, truthy ENV tokens -> INFO-level trace, falsy tokens -> suppress trace. Does not change wire behavior. ENV.DBUS_TRACE_KEY controls the trace environment name. Resolved once per D-Bus proxy.

**Default:**

```json
""
```

**Values / validation:** string; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.TRACE` (CLI `--bluetooth-dbus-trace`, ENV `ASHA_BLUETOOTH_DBUS_TRACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-trace`
- **Environment:** `ASHA_DBUS_TRACE`

### `DBUS.ADDRESS_PARSE_WINDOW`

Characters after a quoted "Address" key searched for the MAC value when the property observer parses GetManagedObjects output from busctl, dbus-send or gdbus; minimum 17 fits a MAC. Affects path resolution, not only diagnostics.

**Default:**

```json
200
```

**Values / validation:** integer >= 17; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.ADDRESS_PARSE_WINDOW` (CLI `--bluetooth-dbus-address-parse-window`, ENV `ASHA_BLUETOOTH_DBUS_ADDRESS_PARSE_WINDOW`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-address-parse-window`
- **Environment:** `ASHA_DBUS_ADDRESS_PARSE_WINDOW`

### `DBUS.PATH_LOG_DEVICE_LIMIT`

Maximum device entries included in path-resolution diagnostic output; 0 omits the entry preview. Not a device-capacity limit.

**Default:**

```json
6
```

**Values / validation:** integer >= 0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PATH_LOG_DEVICE_LIMIT` (CLI `--bluetooth-dbus-path-log-device-limit`, ENV `ASHA_BLUETOOTH_DBUS_PATH_LOG_DEVICE_LIMIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-path-log-device-limit`
- **Environment:** `ASHA_DBUS_PATH_LOG_DEVICE_LIMIT`

### `DBUS.CONNECT_PROXY_MARGIN`

Extra seconds for the proxy caller beyond native Connect's reply deadline; the caller still waits at least CALL_TIMEOUT. Not an extra connection attempt.

**Default:**

```json
5.0
```

**Values / validation:** number >= 0, with CONNECT_TIMEOUT + margin within threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.CONNECT_PROXY_MARGIN` (CLI `--bluetooth-dbus-connect-proxy-margin`, ENV `ASHA_BLUETOOTH_DBUS_CONNECT_PROXY_MARGIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-connect-proxy-margin`
- **Environment:** `ASHA_DBUS_CONNECT_PROXY_MARGIN`

### `DBUS.PAIR_PROXY_MARGIN`

Extra seconds for the proxy caller beyond the automatic Pair reply deadline (PAIR_TIMEOUT, or the caller's own timeout): the caller waits max(CALL_TIMEOUT, deadline + margin), so it observes Pair instead of giving up at CALL_TIMEOUT. Not an extra Pair attempt. The default keeps the default caller wait at 15 s.

**Default:**

```json
5.0
```

**Values / validation:** number >= 0, with PAIR_TIMEOUT + margin within threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_PROXY_MARGIN` (CLI `--bluetooth-pairing-housekeeping-pair-proxy-margin`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIR_PROXY_MARGIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-pair-proxy-margin`
- **Environment:** `ASHA_DBUS_PAIR_PROXY_MARGIN`

### `DBUS.STARTUP_PROXY_MARGIN`

Extra seconds for the proxy caller beyond the native startup/readiness budget (DBUS.STARTUP_TIMEOUT); not a poll interval.

**Default:**

```json
10.0
```

**Values / validation:** number >= 0, with STARTUP_TIMEOUT + margin within threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.STARTUP_PROXY_MARGIN` (CLI `--bluetooth-dbus-startup-proxy-margin`, ENV `ASHA_BLUETOOTH_DBUS_STARTUP_PROXY_MARGIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-startup-proxy-margin`
- **Environment:** `ASHA_DBUS_STARTUP_PROXY_MARGIN`

### `DBUS.AGENT_PROXY_TIMEOUT`

Seconds allowed for the caller to await Agent1 setup through the proxy; separate from, and at least, the registration reply deadline (AGENT_WIRE_TIMEOUT), so that reply is never abandoned.

**Default:**

```json
10.0
```

**Values / validation:** number 0.001..threading.TIMEOUT_MAX, >= AGENT_WIRE_TIMEOUT; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_PROXY_TIMEOUT` (CLI `--bluetooth-pairing-agent-agent-proxy-timeout`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_PROXY_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-proxy-timeout`
- **Environment:** `ASHA_DBUS_AGENT_PROXY_TIMEOUT`

### `DBUS.AGENT_WIRE_TIMEOUT`

Seconds for native Agent1 registration calls. Failure prevents continuing past the registration barrier when native agent mode is requested.

**Default:**

```json
5.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); DBUS.AGENT_PROXY_TIMEOUT must be at least this value; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_WIRE_TIMEOUT` (CLI `--bluetooth-pairing-agent-agent-wire-timeout`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_WIRE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-wire-timeout`
- **Environment:** `ASHA_DBUS_AGENT_WIRE_TIMEOUT`

### `DBUS.MANUAL_PAIR_PROXY_TIMEOUT`

Seconds allowed for the manual Pair proxy result; dedicated budget, not the normal automatic pair timeout, and at least MANUAL_PAIR_WIRE_TIMEOUT. Unknown outcome must not trigger another Pair automatically.

**Default:**

```json
65.0
```

**Values / validation:** number 0.001..threading.TIMEOUT_MAX, >= MANUAL_PAIR_WIRE_TIMEOUT; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_PROXY_TIMEOUT` (CLI `--bluetooth-pairing-manual-manual-pair-proxy-timeout`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_MANUAL_PAIR_PROXY_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-manual-pair-proxy-timeout`
- **Environment:** `ASHA_DBUS_MANUAL_PAIR_PROXY_TIMEOUT`

### `DBUS.MANUAL_PAIR_WIRE_TIMEOUT`

Seconds native manual Pair may wait for its reply; pair may remain remotely in progress after a local timeout. No automatic repeat/removal.

**Default:**

```json
60.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); DBUS.MANUAL_PAIR_PROXY_TIMEOUT must be at least this value; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_WIRE_TIMEOUT` (CLI `--bluetooth-pairing-manual-manual-pair-wire-timeout`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_MANUAL_PAIR_WIRE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-manual-pair-wire-timeout`
- **Environment:** `ASHA_DBUS_MANUAL_PAIR_WIRE_TIMEOUT`

### `DBUS.ADAPTER_PROPERTY_TIMEOUT`

Seconds for native adapter-property operations; separate from explicit startup preflight per-property cap.

**Default:**

```json
2.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.ADAPTER_PROPERTY_TIMEOUT` (CLI `--bluetooth-adapter-power-adapter-property-timeout`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_ADAPTER_PROPERTY_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-adapter-property-timeout`
- **Environment:** `ASHA_DBUS_ADAPTER_PROPERTY_TIMEOUT`

### `DBUS.DISCOVERY_TIMEOUT`

Seconds for native start/stop discovery operations; not the scanner's overall lifetime.

**Default:**

```json
5.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); session restart required.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.DISCOVERY_TIMEOUT` (CLI `--bluetooth-discovery-scan-discovery-timeout`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_DISCOVERY_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-discovery-timeout`
- **Environment:** `ASHA_DBUS_DISCOVERY_TIMEOUT`

### `DBUS.POWER_OFF_TIMEOUT`

Seconds for native adapter power-off request; a missing reply is not proof the adapter stayed on.

**Default:**

```json
5.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.POWER_OFF_TIMEOUT` (CLI `--bluetooth-adapter-power-power-off-timeout`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_POWER_OFF_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-power-off-timeout`
- **Environment:** `ASHA_DBUS_POWER_OFF_TIMEOUT`

### `DBUS.ADVERTISEMENT_TIMEOUT`

Seconds for native advertisement registration/unregistration operations.

**Default:**

```json
10.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); session restart required.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.ADVERTISEMENT_TIMEOUT` (CLI `--bluetooth-advertisement-advertisement-timeout`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_ADVERTISEMENT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-advertisement-timeout`
- **Environment:** `ASHA_DBUS_ADVERTISEMENT_TIMEOUT`

### `DBUS.ASYNC_WIRE_TIMEOUT_CAP`

Maximum seconds for ordinary native asynchronous calls and native Device1 property reads using the default wire budget; operation-specific overrides retain their own deadlines.

**Default:**

```json
10.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.ASYNC_WIRE_TIMEOUT_CAP` (CLI `--bluetooth-dbus-async-wire-timeout-cap`, ENV `ASHA_BLUETOOTH_DBUS_ASYNC_WIRE_TIMEOUT_CAP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-async-wire-timeout-cap`
- **Environment:** `ASHA_DBUS_ASYNC_WIRE_TIMEOUT_CAP`

### `DBUS.ASYNC_WIRE_BUDGET_FRACTION`

Fraction of the available call budget used as the default wire timeout, also bounded by ASYNC_WIRE_TIMEOUT_CAP. Leaves caller-side completion room; no extra retries.

**Default:**

```json
0.8
```

**Values / validation:** number 0.01..1.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.ASYNC_WIRE_BUDGET_FRACTION` (CLI `--bluetooth-dbus-async-wire-budget-fraction`, ENV `ASHA_BLUETOOTH_DBUS_ASYNC_WIRE_BUDGET_FRACTION`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-async-wire-budget-fraction`
- **Environment:** `ASHA_DBUS_ASYNC_WIRE_BUDGET_FRACTION`

### `DBUS.AGENT`

True enables the owned native BlueZ Agent1 registration barrier before BlueZ work: --enable-bluetooth then only prepares the OS, the native backend and the bluetoothctl pool defer BlueZ contact, and the lifecycle registers Agent1 first. False omits that owned-agent mode. Registration failure is fatal to that startup path, not bypassed by AGENT_PROCEED_ON_FAILURE.

**Default:**

```json
false
```

**Values / validation:** boolean; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT` (CLI `--bluetooth-pairing-agent-agent`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent`
- **Environment:** `ASHA_DBUS_AGENT`

### `DBUS.AGENT_PROCEED_ON_FAILURE`

Unsupported True is rejected during configuration validation and direct lifecycle construction, before transport/Agent1 side effects. Native Agent1 registration success remains mandatory when agent mode is requested.

IGNORED COMPATIBILITY KEY: retained accepted boolean, but native Agent1 registration success is mandatory when agent mode is requested. True does NOT permit proceeding after failure.

**Default:**

```json
false
```

**Values / validation:** False only; no safe fallback implementation exists.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_PROCEED_ON_FAILURE` (CLI `--bluetooth-pairing-agent-agent-proceed-on-failure`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_PROCEED_ON_FAILURE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-proceed-on-failure`
- **Environment:** `ASHA_DBUS_AGENT_PROCEED_ON_FAILURE`

### `DBUS.POWER_CONTROL`

True enables native adapter power control where the existing lifecycle supports it (Powered=false on disconnect); False avoids that native power-off policy. Explicit preflight and the existing CLI shutdown fallback remain separate paths.

**Default:**

```json
false
```

**Values / validation:** boolean; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.POWER_CONTROL` (CLI `--bluetooth-adapter-power-power-control`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_POWER_CONTROL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-power-control`
- **Environment:** `ASHA_DBUS_POWER_CONTROL`

### `DBUS.SERVICE_NAME`

D-Bus well-known service name for BlueZ, normally org.bluez, used by startup, advertisement, the native backend, controller recovery and the CLI property reader. Change only for a compatible test/fork service; not an adapter path.

**Default:**

```json
"org.bluez"
```

**Values / validation:** D-Bus bus name; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.SERVICE_NAME` (CLI `--bluetooth-dbus-service-name`, ENV `ASHA_BLUETOOTH_DBUS_SERVICE_NAME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-service-name`
- **Environment:** `ASHA_DBUS_SERVICE_NAME`

### `DBUS.ADAPTER_PATH`

Active native adapter object path, e.g. /org/bluez/hci0; change to an actually exported adapter. BT.ADAPTER_PATH is a compatibility name; DBUS wins same-tier ties, with ENV > CLI > JSON > defaults across both names.

**Default:**

```json
"/org/bluez/hci0"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADAPTER.PATH.ADAPTER_PATH` (CLI `--bluetooth-adapter-path-adapter-path`, ENV `ASHA_BLUETOOTH_ADAPTER_PATH_ADAPTER_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-adapter-path`
- **Environment:** `ASHA_DBUS_ADAPTER_PATH`

### `DBUS.AD_MANAGER_IFACE`

Native advertisement-manager interface name, normally org.bluez.LEAdvertisingManager1; must match BlueZ's wire API.

**Default:**

```json
"org.bluez.LEAdvertisingManager1"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_MANAGER_IFACE` (CLI `--bluetooth-advertisement-ad-manager-iface`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_MANAGER_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-ad-manager-iface`
- **Environment:** `ASHA_DBUS_AD_MANAGER_IFACE`

### `DBUS.AD_PATH_BASE`

Object-path prefix used for exporting application advertisements. Concatenating a nonnegative integer index must yield a valid D-Bus object path; this is not a filesystem path.

**Default:**

```json
"/org/bluez/example/advertisement"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_PATH_BASE` (CLI `--bluetooth-advertisement-ad-path-base`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_PATH_BASE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-ad-path-base`
- **Environment:** `ASHA_DBUS_AD_PATH_BASE`

### `DBUS.AD_IFACE`

Interface for advertisement properties and exported Release. The runtime export class is compiled from the immutable profile, not import-bound. Must be a valid D-Bus interface, distinct from DBUS.PROPERTIES_IFACE. Normally org.bluez.LEAdvertisement1; custom names require a compatible peer.

Interface for the advertisement property namespace and exported Release method, normally org.bluez.LEAdvertisement1. Export metadata is compiled at construction from a frozen profile, not bound at import. Must be a valid interface name distinct from DBUS.PROPERTIES_IFACE; custom names require a compatible peer. Session restart required.

**Default:**

```json
"org.bluez.LEAdvertisement1"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_IFACE` (CLI `--bluetooth-advertisement-ad-iface`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-ad-iface`
- **Environment:** `ASHA_DBUS_AD_IFACE`

### `DBUS.CALL_TIMEOUT`

Default seconds a caller waits for an ordinary native proxy call, absent a more specific budget (connect, automatic and manual Pair, Agent1 and startup have their own), and the floor of the connect and automatic Pair caller waits. Also the base of the default reply deadline (times ASYNC_WIRE_BUDGET_FRACTION, capped by ASYNC_WIRE_TIMEOUT_CAP).

**Default:**

```json
15.0
```

**Values / validation:** number 0.1..threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.CALL_TIMEOUT` (CLI `--bluetooth-dbus-call-timeout`, ENV `ASHA_BLUETOOTH_DBUS_CALL_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-call-timeout`
- **Environment:** `ASHA_DBUS_CALL_TIMEOUT`

### `DBUS.STARTUP_TIMEOUT`

Overall seconds for explicit --enable-bluetooth adapter-readiness preflight; probes/set attempts are bounded within it. Does not repeatedly power the radio during normal runtime.

**Default:**

```json
20.0
```

**Values / validation:** number; minimum 0.1; maximum 120.0.

- **Canonical name:** `BLUETOOTH.DBUS.STARTUP_TIMEOUT` (CLI `--bluetooth-dbus-startup-timeout`, ENV `ASHA_BLUETOOTH_DBUS_STARTUP_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-startup-timeout`
- **Environment:** `ASHA_DBUS_STARTUP_TIMEOUT`

### `DBUS.STARTUP_POLL_INTERVAL`

Seconds between explicit preflight readiness observations; distinct from CLI BT.INIT_POLL_INTERVAL.

**Default:**

```json
0.2
```

**Values / validation:** number; minimum 0.01; maximum 2.0.

- **Canonical name:** `BLUETOOTH.DBUS.STARTUP_POLL_INTERVAL` (CLI `--bluetooth-dbus-startup-poll-interval`, ENV `ASHA_BLUETOOTH_DBUS_STARTUP_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-startup-poll-interval`
- **Environment:** `ASHA_DBUS_STARTUP_POLL_INTERVAL`

### `DBUS.CONNECT_TIMEOUT`

Seconds for the native Connect reply deadline; the caller waits max(CALL_TIMEOUT, this + CONNECT_PROXY_MARGIN). Not permission to retry an uncertain GATT write.

**Default:**

```json
30.0
```

**Values / validation:** number 0.1..300.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.CONNECT_TIMEOUT` (CLI `--bluetooth-dbus-connect-timeout`, ENV `ASHA_BLUETOOTH_DBUS_CONNECT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-connect-timeout`
- **Environment:** `ASHA_DBUS_CONNECT_TIMEOUT`

### `DBUS.WORKER_JOIN_TIMEOUT`

Seconds allowed to join the native proxy worker, and then its GLib loop thread, at shutdown; 0 only checks. Does not guarantee all remote calls completed.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.WORKER_JOIN_TIMEOUT` (CLI `--bluetooth-dbus-worker-join-timeout`, ENV `ASHA_BLUETOOTH_DBUS_WORKER_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-worker-join-timeout`
- **Environment:** `ASHA_DBUS_WORKER_JOIN_TIMEOUT`

### `DBUS.PAIR_TIMEOUT`

Default reply deadline in seconds for the ordinary/automatic pairing API when no caller override is given. Its caller waits max(CALL_TIMEOUT, deadline + PAIR_PROXY_MARGIN), so Pair may run for its whole deadline. GTK manual Pair uses dedicated MANUAL_PAIR_* budgets instead.

**Default:**

```json
10.0
```

**Values / validation:** number 0.001..2147483.647 (dbus-python reply limit); session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TIMEOUT` (CLI `--bluetooth-pairing-housekeeping-pair-timeout`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIR_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-pair-timeout`
- **Environment:** `ASHA_DBUS_PAIR_TIMEOUT`

### `DBUS.PAIR_UNKNOWN_STATE_POLICY`

What automatic pairing (pair_device, run after a matching device connects) does when a Device1 Paired or Bonded read fails or times out, so the pairing state is unknown. 'fail_closed': no Pair and a warning; Paired=True still skips Pair when only Bonded is unreadable. 'fail_open': the earlier behaviour, Pair as if unpaired (also when Paired=True and only Bonded is unreadable), which can remove and recreate an existing bond. Read values and a missing Bonded property (BlueZ "No such property") are unaffected.

**Default:**

```json
"fail_closed"
```

**Values / validation:** string; choices 'fail_closed', 'fail_open'; session restart required.

Only the automatic Pair after connect (`pair_device`) uses this setting. The pairing state is unknown
when the Paired read, or the Bonded read, raises any D-Bus error or passes its reply deadline (the
ordinary D-Bus reply deadline; a timeout is a `NoReply` error). The one exception is Bonded answering
`org.freedesktop.DBus.Error.InvalidArgs` with "No such property": the property does not exist, the
successfully read Paired decides (false pairs, true skips) and the policy is not consulted.

Keep `fail_closed` unless your adapter or BlueZ setup regularly fails these reads and a device then stays unpaired; with
`fail_open` such a failure pairs the device again, and pairing an already bonded hearing aid can remove
and recreate its bond. The `--manual-pairing` pre-check and the bluetoothctl backend are not affected.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_UNKNOWN_STATE_POLICY` (CLI `--bluetooth-pairing-housekeeping-pair-unknown-state-policy`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIR_UNKNOWN_STATE_POLICY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-pair-unknown-state-policy`
- **Environment:** `ASHA_DBUS_PAIR_UNKNOWN_STATE_POLICY`

### `DBUS.MAINLOOP_START_DELAY`

Seconds of settle delay after starting the proxy-owned GLib loop in applicable headless wiring. GTK uses its existing default context, not another competing loop.

**Default:**

```json
0.05
```

**Values / validation:** number 0.0..5.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.MAINLOOP_START_DELAY` (CLI `--bluetooth-dbus-mainloop-start-delay`, ENV `ASHA_BLUETOOTH_DBUS_MAINLOOP_START_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-mainloop-start-delay`
- **Environment:** `ASHA_DBUS_MAINLOOP_START_DELAY`

### `DBUS.INTERFACE_WAIT_TIMEOUT`

Default seconds allowed for the worker-created native interface to appear; advertisement has its own consumer wait override.

**Default:**

```json
5.0
```

**Values / validation:** number 0.1..300.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.INTERFACE_WAIT_TIMEOUT` (CLI `--bluetooth-dbus-interface-wait-timeout`, ENV `ASHA_BLUETOOTH_DBUS_INTERFACE_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-interface-wait-timeout`
- **Environment:** `ASHA_DBUS_INTERFACE_WAIT_TIMEOUT`

### `DBUS.INTERFACE_WAIT_POLL_INTERVAL`

Seconds between checks for native-interface construction completion.

**Default:**

```json
0.01
```

**Values / validation:** number 0.001..1.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.INTERFACE_WAIT_POLL_INTERVAL` (CLI `--bluetooth-dbus-interface-wait-poll-interval`, ENV `ASHA_BLUETOOTH_DBUS_INTERFACE_WAIT_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-interface-wait-poll-interval`
- **Environment:** `ASHA_DBUS_INTERFACE_WAIT_POLL_INTERVAL`

### `DBUS.PATH_MISS_LOG_INTERVAL`

Seconds between repeated no-Device1 diagnostic messages for an address in the native backend; 0 removes that log rate limit, not lookup filtering.

**Default:**

```json
30.0
```

**Values / validation:** number 0.0..3600.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PATH_MISS_LOG_INTERVAL` (CLI `--bluetooth-dbus-path-miss-log-interval`, ENV `ASHA_BLUETOOTH_DBUS_PATH_MISS_LOG_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-path-miss-log-interval`
- **Environment:** `ASHA_DBUS_PATH_MISS_LOG_INTERVAL`

### `DBUS.CACHE_MAX_SIZE`

Bound on the native address-to-device and automatic characteristic caches and on the CLI property reader's path, adapter and sweep caches, each cleared wholesale when exceeded. NOT a capacity/TTL setting for GTK's separate connection-scoped cache.

**Default:**

```json
64
```

**Values / validation:** integer 1..100000; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.CACHE_MAX_SIZE` (CLI `--bluetooth-dbus-cache-max-size`, ENV `ASHA_BLUETOOTH_DBUS_CACHE_MAX_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-cache-max-size`
- **Environment:** `ASHA_DBUS_CACHE_MAX_SIZE`

### `DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS`

Maximum Connect attempts within one native Connect operation. Only when BlueZ reports the resolved device object missing (UnknownObject) is the path re-resolved and Connect repeated, up to this many attempts in total; 1 disables re-resolution. Success, any other error, a timeout or a device that no longer resolves ends the operation. Not retries of GTK WriteValue after an uncertain response.

**Default:**

```json
2
```

**Values / validation:** integer 1..10; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS` (CLI `--bluetooth-dbus-connect-path-resolve-attempts`, ENV `ASHA_BLUETOOTH_DBUS_CONNECT_PATH_RESOLVE_ATTEMPTS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-connect-path-resolve-attempts`
- **Environment:** `ASHA_DBUS_CONNECT_PATH_RESOLVE_ATTEMPTS`

### `DBUS.PATH_NEG_TTL`

Seconds a failed device-path lookup is cached by the CLI property observer; 0 removes negative-cache duration. Not GTK connection-cache lifetime.

**Default:**

```json
10.0
```

**Values / validation:** number 0.0..300.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PATH_NEG_TTL` (CLI `--bluetooth-dbus-path-neg-ttl`, ENV `ASHA_BLUETOOTH_DBUS_PATH_NEG_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-path-neg-ttl`
- **Environment:** `ASHA_DBUS_PATH_NEG_TTL`

### `DBUS.PROP_SWEEP_RETRY_SECS`

Seconds of backoff after a failed full ObjectManager property sweep in the CLI property observer.

**Default:**

```json
5.0
```

**Values / validation:** number 0.0..300.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROP_SWEEP_RETRY_SECS` (CLI `--bluetooth-dbus-prop-sweep-retry-secs`, ENV `ASHA_BLUETOOTH_DBUS_PROP_SWEEP_RETRY_SECS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-prop-sweep-retry-secs`
- **Environment:** `ASHA_DBUS_PROP_SWEEP_RETRY_SECS`

### `DBUS.PROP_READ_TIMEOUT`

Seconds per property-observer subprocess read; does not control native manual characteristic writes.

**Default:**

```json
1.5
```

**Values / validation:** number 0.1..60.0; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROP_READ_TIMEOUT` (CLI `--bluetooth-dbus-prop-read-timeout`, ENV `ASHA_BLUETOOTH_DBUS_PROP_READ_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-prop-read-timeout`
- **Environment:** `ASHA_DBUS_PROP_READ_TIMEOUT`

### `DBUS.PROP_SNIPPET_CHARS`

Character limit for raw/error property-observer log snippets.

**Default:**

```json
200
```

**Values / validation:** integer 20..10000; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROP_SNIPPET_CHARS` (CLI `--bluetooth-dbus-prop-snippet-chars`, ENV `ASHA_BLUETOOTH_DBUS_PROP_SNIPPET_CHARS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-prop-snippet-chars`
- **Environment:** `ASHA_DBUS_PROP_SNIPPET_CHARS`

### `DBUS.SYSFS_ADAPTER_DIR`

Filesystem directory enumerated for adapter discovery by the property observer; normally /sys/class/bluetooth. Not a D-Bus object path.

**Default:**

```json
"/sys/class/bluetooth"
```

**Values / validation:** nonempty path without NUL; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.PATH.SYSFS_ADAPTER_DIR` (CLI `--bluetooth-adapter-path-sysfs-adapter-dir`, ENV `ASHA_BLUETOOTH_ADAPTER_PATH_SYSFS_ADAPTER_DIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-sysfs-adapter-dir`
- **Environment:** `ASHA_DBUS_SYSFS_ADAPTER_DIR`

### `DBUS.DEFAULT_ADAPTER`

Adapter name, normally hci0, that the property observer always tries: first when SYSFS_ADAPTER_DIR does not list it, otherwise in sorted order; also the adapter of mac_to_object_path() when none is given. Not proof that hardware exists.

**Default:**

```json
"hci0"
```

**Values / validation:** D-Bus object-path element ([A-Za-z0-9_]+); session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.PATH.DEFAULT_ADAPTER` (CLI `--bluetooth-adapter-path-default-adapter`, ENV `ASHA_BLUETOOTH_ADAPTER_PATH_DEFAULT_ADAPTER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-default-adapter`
- **Environment:** `ASHA_DBUS_DEFAULT_ADAPTER`

### `DBUS.DEVICE_IFACE`

BlueZ device interface wire name, normally org.bluez.Device1: device selection by Address, Connected/ServicesResolved reads and device calls in the native backend, connected-device checks in controller recovery, and CLI property reads.

**Default:**

```json
"org.bluez.Device1"
```

**Values / validation:** D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.DEVICE_IFACE` (CLI `--bluetooth-dbus-device-iface`, ENV `ASHA_BLUETOOTH_DBUS_DEVICE_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-device-iface`
- **Environment:** `ASHA_DBUS_DEVICE_IFACE`

### `DBUS.ADAPTER_IFACE`

BlueZ adapter interface wire name, normally org.bluez.Adapter1, used for adapter state, power and discovery by startup, the native backend and controller recovery.

**Default:**

```json
"org.bluez.Adapter1"
```

**Values / validation:** D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.PATH.ADAPTER_IFACE` (CLI `--bluetooth-adapter-path-adapter-iface`, ENV `ASHA_BLUETOOTH_ADAPTER_PATH_ADAPTER_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-adapter-iface`
- **Environment:** `ASHA_DBUS_ADAPTER_IFACE`

### `DBUS.GATT_SERVICE_IFACE`

BlueZ GATT service interface wire name, normally org.bluez.GattService1; used to verify characteristic-service-device ownership during native characteristic resolution.

**Default:**

```json
"org.bluez.GattService1"
```

**Values / validation:** D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.GATT_SERVICE_IFACE` (CLI `--bluetooth-dbus-gatt-service-iface`, ENV `ASHA_BLUETOOTH_DBUS_GATT_SERVICE_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-gatt-service-iface`
- **Environment:** `ASHA_DBUS_GATT_SERVICE_IFACE`

### `DBUS.GATT_CHAR_IFACE`

BlueZ characteristic interface wire name, normally org.bluez.GattCharacteristic1, for native UUID lookup and characteristic operations.

**Default:**

```json
"org.bluez.GattCharacteristic1"
```

**Values / validation:** D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.GATT_CHAR_IFACE` (CLI `--bluetooth-dbus-gatt-char-iface`, ENV `ASHA_BLUETOOTH_DBUS_GATT_CHAR_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-gatt-char-iface`
- **Environment:** `ASHA_DBUS_GATT_CHAR_IFACE`

### `DBUS.OBJECT_MANAGER_IFACE`

D-Bus ObjectManager interface wire name for GetManagedObjects and interface add/remove notifications in the native backend, controller recovery and the CLI property reader.

**Default:**

```json
"org.freedesktop.DBus.ObjectManager"
```

**Values / validation:** D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.OBJECT_MANAGER_IFACE` (CLI `--bluetooth-dbus-object-manager-iface`, ENV `ASHA_BLUETOOTH_DBUS_OBJECT_MANAGER_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-object-manager-iface`
- **Environment:** `ASHA_DBUS_OBJECT_MANAGER_IFACE`

### `DBUS.AGENT_MANAGER_IFACE`

BlueZ agent-manager interface wire name, normally org.bluez.AgentManager1, used by the native backend to register and unregister the application's Agent1 (DBUS.AGENT). Change only with a compatible test/fork service.

**Default:**

```json
"org.bluez.AgentManager1"
```

**Values / validation:** D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_MANAGER_IFACE` (CLI `--bluetooth-pairing-agent-agent-manager-iface`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_MANAGER_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-manager-iface`
- **Environment:** `ASHA_DBUS_AGENT_MANAGER_IFACE`

### `DBUS.PROPERTIES_IFACE`

D-Bus Properties interface wire name for BlueZ property reads/changes (startup, native backend, controller recovery, CLI property reader) and the advertisement export's GetAll method. Change only with a compatible service; standard D-Bus wiring still expects its protocol. The GNOME rfkill integration uses CONTROLLER.GNOME_PROPERTIES_IFACE instead.

**Default:**

```json
"org.freedesktop.DBus.Properties"
```

**Values / validation:** D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROPERTIES_IFACE` (CLI `--bluetooth-dbus-properties-iface`, ENV `ASHA_BLUETOOTH_DBUS_PROPERTIES_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-properties-iface`
- **Environment:** `ASHA_DBUS_PROPERTIES_IFACE`

### `DBUS.UUID_BASE_FMT`

%-format string with one %s slot expanding a short UUID accepted by SHORT_UUID_PATTERN into the Bluetooth base UUID for native characteristic lookup; full UUID inputs are not rewritten. The expansion must be the lowercase canonical 128-bit form BlueZ reports; the standard base is 0000xxxx-0000-1000-8000-00805f9b34fb.

**Default:**

```json
"0000%s-0000-1000-8000-00805f9b34fb"
```

**Values / validation:** format string with one %s slot; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.UUID_BASE_FMT` (CLI `--bluetooth-dbus-uuid-base-fmt`, ENV `ASHA_BLUETOOTH_DBUS_UUID_BASE_FMT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-uuid-base-fmt`
- **Environment:** `ASHA_DBUS_UUID_BASE_FMT`

### `DBUS.SHORT_UUID_PATTERN`

Regex deciding which lowercase UUID inputs are expanded through UUID_BASE_FMT; default accepts exactly four hexadecimal characters. Every representative input it accepts (1-8 hex digits, a 0x form, a full UUID) must expand to a canonical UUID; a pattern that matches nothing disables expansion.

**Default:**

```json
"^[0-9a-f]{4}$"
```

**Values / validation:** Python regex; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.SHORT_UUID_PATTERN` (CLI `--bluetooth-dbus-short-uuid-pattern`, ENV `ASHA_BLUETOOTH_DBUS_SHORT_UUID_PATTERN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-short-uuid-pattern`
- **Environment:** `ASHA_DBUS_SHORT_UUID_PATTERN`

### `DBUS.DEVICE_PATH_FMT`

%-format BlueZ Device1 object-path layout used by the CLI property reader: the first %s is the adapter (DEFAULT_ADAPTER or a SYSFS_ADAPTER_DIR entry), the second the address with ':' replaced by '_' in upper case. The same layout recognizes device paths in GetManagedObjects output and extracts their adapter. Paths built from it are only guesses; the ObjectManager Address match stays authoritative.

**Default:**

```json
"/org/bluez/%s/dev_%s"
```

**Values / validation:** string with exactly two %s slots and no other % directive that renders a valid D-Bus object path; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.DEVICE_PATH_FMT` (CLI `--bluetooth-dbus-device-path-fmt`, ENV `ASHA_BLUETOOTH_DBUS_DEVICE_PATH_FMT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-device-path-fmt`
- **Environment:** `ASHA_DBUS_DEVICE_PATH_FMT`

### `DBUS.PROP_TOOL_ORDER`

Fallback order of the CLI property-reader tools; each entry names the command syntax and output parser (busctl, dbus-send or gdbus). Tools left out are never run; an empty list disables the CLI reader (reads report unobservable and callers fall back to the bluetoothctl poll).

**Default:**

```json
[
  "busctl",
  "dbus-send",
  "gdbus"
]
```

**Values / validation:** list of distinct names from busctl, dbus-send, gdbus (may be empty); session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROP_TOOL_ORDER` (CLI `--bluetooth-dbus-prop-tool-order`, ENV `ASHA_BLUETOOTH_DBUS_PROP_TOOL_ORDER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-prop-tool-order`
- **Environment:** `ASHA_DBUS_PROP_TOOL_ORDER`

### `DBUS.PROP_BUSCTL_COMMAND`

argv prefix for the busctl-syntax property-reader tool; the reader appends --system and the call arguments. Availability is probed on PATH with its first element. Not the controller-recovery busctl (CONTROLLER.BUSCTL_COMMAND).

**Default:**

```json
[
  "busctl"
]
```

**Values / validation:** list of NUL-free argv strings with a nonblank executable; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROP_BUSCTL_COMMAND` (CLI `--bluetooth-dbus-prop-busctl-command`, ENV `ASHA_BLUETOOTH_DBUS_PROP_BUSCTL_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-prop-busctl-command`
- **Environment:** `ASHA_DBUS_PROP_BUSCTL_COMMAND`

### `DBUS.PROP_DBUS_SEND_COMMAND`

argv prefix for the dbus-send-syntax property-reader tool; the reader appends --system --print-reply and the call arguments. Availability is probed on PATH with its first element.

**Default:**

```json
[
  "dbus-send"
]
```

**Values / validation:** list of NUL-free argv strings with a nonblank executable; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROP_DBUS_SEND_COMMAND` (CLI `--bluetooth-dbus-prop-dbus-send-command`, ENV `ASHA_BLUETOOTH_DBUS_PROP_DBUS_SEND_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-prop-dbus-send-command`
- **Environment:** `ASHA_DBUS_PROP_DBUS_SEND_COMMAND`

### `DBUS.PROP_GDBUS_COMMAND`

argv prefix for the gdbus-syntax property-reader tool; the reader appends call --system and the call arguments. Availability is probed on PATH with its first element. Not the controller-recovery gdbus (CONTROLLER.GDBUS_COMMAND).

**Default:**

```json
[
  "gdbus"
]
```

**Values / validation:** list of NUL-free argv strings with a nonblank executable; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.PROP_GDBUS_COMMAND` (CLI `--bluetooth-dbus-prop-gdbus-command`, ENV `ASHA_BLUETOOTH_DBUS_PROP_GDBUS_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-prop-gdbus-command`
- **Environment:** `ASHA_DBUS_PROP_GDBUS_COMMAND`

### `DBUS.AGENT_MANAGER_PATH`

Object path of the BlueZ agent manager that RegisterAgent and UnregisterAgent are sent to, normally /org/bluez (BlueZ agent API). Change only with a compatible test/fork service.

**Default:**

```json
"/org/bluez"
```

**Values / validation:** D-Bus object path; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_MANAGER_PATH` (CLI `--bluetooth-pairing-agent-agent-manager-path`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_MANAGER_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-manager-path`
- **Environment:** `ASHA_DBUS_AGENT_MANAGER_PATH`

### `DBUS.AGENT_PATH`

Object path at which the application exports its Agent1 and registers it with BlueZ (DBUS.AGENT). Must not collide with another object exported on the same connection.

**Default:**

```json
"/org/asha_manager/agent"
```

**Values / validation:** D-Bus object path other than /; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_PATH` (CLI `--bluetooth-pairing-agent-agent-path`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-path`
- **Environment:** `ASHA_DBUS_AGENT_PATH`

### `DBUS.AGENT_CAPABILITY`

IO capability sent with RegisterAgent. It changes which pairing requests BlueZ sends: with `DBUS.AGENT_AUTO_AUTHORIZE` off the exported agent has no authorization policy and cancels every PIN, passkey, confirmation and authorization request, so capabilities other than NoInputNoOutput make such pairings fail instead of using just-works; with it on (the default) the tracked-device policy approves the confirmation requests of devices the manager itself tracks.

**Default:**

```json
"NoInputNoOutput"
```

**Values / validation:** DisplayOnly, DisplayYesNo, KeyboardOnly, NoInputNoOutput or KeyboardDisplay; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_CAPABILITY` (CLI `--bluetooth-pairing-agent-agent-capability`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_CAPABILITY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-capability`
- **Environment:** `ASHA_DBUS_AGENT_CAPABILITY`

### `DBUS.AGENT_AUTO_AUTHORIZE`

Approve the Just Works pairing confirmation BlueZ forwards to the agent for devices this manager tracks. An aid's ASHA GATT requires an encrypted link; when the keys are missing the aid initiates LE pairing and BlueZ asks the default agent to authorize the numeric-comparison step — a headless manager that cancels that request kills its own connection (SMP "numeric comparison failed", link dropped, the setup side lost). With this on (the default) the confirmation, authorization and service-authorization requests of tracked devices are approved; everything else — strangers, PIN and passkey requests — is still refused fail-closed. Turn it off to restore the original always-cancel posture.

**Default:**

```json
true
```

**Values / validation:** boolean; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_AUTO_AUTHORIZE` (CLI `--bluetooth-pairing-agent-agent-auto-authorize`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_AUTO_AUTHORIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-auto-authorize`
- **Environment:** `ASHA_DBUS_AGENT_AUTO_AUTHORIZE`

### `DBUS.AGENT_IFACE`

Interface name under which the application's agent methods (Release, RequestPinCode, ... Cancel) are exported, normally org.bluez.Agent1. BlueZ calls this interface; change only with a compatible test/fork service.

**Default:**

```json
"org.bluez.Agent1"
```

**Values / validation:** D-Bus interface name, not an org.freedesktop.DBus.* standard interface; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_IFACE` (CLI `--bluetooth-pairing-agent-agent-iface`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-iface`
- **Environment:** `ASHA_DBUS_AGENT_IFACE`

### `DBUS.MANUAL_PAIR_RETRYABLE_ERRORS`

D-Bus error names that make a native manual Pair/Connect attempt retryable (the next manual submission may try again) instead of suspending submissions.

**Default:**

```json
[
  "org.bluez.Error.ConnectionAttemptFailed"
]
```

**Values / validation:** list of D-Bus error names (dotted, like an interface name); empty never matches; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_RETRYABLE_ERRORS` (CLI `--bluetooth-pairing-manual-manual-pair-retryable-errors`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_MANUAL_PAIR_RETRYABLE_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-manual-pair-retryable-errors`
- **Environment:** `ASHA_DBUS_MANUAL_PAIR_RETRYABLE_ERRORS`

### `DBUS.MANUAL_PAIR_ABORT_ERROR`

D-Bus error name that, together with MANUAL_PAIR_ABORT_DETAIL in the error message, marks a locally aborted LE connection as retryable during native manual pairing.

**Default:**

```json
"org.bluez.Error.Failed"
```

**Values / validation:** D-Bus error name, or empty to disable this rule; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_ABORT_ERROR` (CLI `--bluetooth-pairing-manual-manual-pair-abort-error`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_MANUAL_PAIR_ABORT_ERROR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-manual-pair-abort-error`
- **Environment:** `ASHA_DBUS_MANUAL_PAIR_ABORT_ERROR`

### `DBUS.MANUAL_PAIR_ABORT_DETAIL`

Substring of the MANUAL_PAIR_ABORT_ERROR message that marks a locally aborted LE connection (BlueZ reason text). Case-sensitive.

**Default:**

```json
"le-connection-abort-by-local"
```

**Values / validation:** NUL-free text, or empty to disable this rule; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_ABORT_DETAIL` (CLI `--bluetooth-pairing-manual-manual-pair-abort-detail`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_MANUAL_PAIR_ABORT_DETAIL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-manual-pair-abort-detail`
- **Environment:** `ASHA_DBUS_MANUAL_PAIR_ABORT_DETAIL`

### `DBUS.MANUAL_PAIR_REJECTED_ERRORS`

D-Bus error names that end a native manual Pair/Connect attempt as rejected (definitive failure). Names in neither list suspend further submissions as an unresolved outcome.

**Default:**

```json
[
  "org.bluez.Error.AuthenticationRejected",
  "org.bluez.Error.AuthenticationCanceled",
  "org.bluez.Error.AuthenticationFailed",
  "org.bluez.Error.AuthenticationTimeout",
  "org.bluez.Error.NotReady",
  "org.bluez.Error.NotSupported",
  "org.bluez.Error.AlreadyExists",
  "org.freedesktop.DBus.Error.UnknownObject"
]
```

**Values / validation:** list of D-Bus error names (dotted, like an interface name); empty never matches; disjoint from MANUAL_PAIR_RETRYABLE_ERRORS; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_REJECTED_ERRORS` (CLI `--bluetooth-pairing-manual-manual-pair-rejected-errors`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_MANUAL_PAIR_REJECTED_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-manual-pair-rejected-errors`
- **Environment:** `ASHA_DBUS_MANUAL_PAIR_REJECTED_ERRORS`

### `DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS`

D-Bus error names after which a native Connect outcome is unknown (reply timeout, connect still in progress): the attempt is reported as a timeout instead of a definitive failure, so it is not retried immediately.

**Default:**

```json
[
  "org.freedesktop.DBus.Error.NoReply",
  "org.freedesktop.DBus.Error.Timeout",
  "org.bluez.Error.InProgress"
]
```

**Values / validation:** list of D-Bus error names (dotted, like an interface name); empty never matches; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS` (CLI `--bluetooth-dbus-connect-unknown-outcome-errors`, ENV `ASHA_BLUETOOTH_DBUS_CONNECT_UNKNOWN_OUTCOME_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-connect-unknown-outcome-errors`
- **Environment:** `ASHA_DBUS_CONNECT_UNKNOWN_OUTCOME_ERRORS`

### `DBUS.DISCOVERY_IN_PROGRESS_ERRORS`

D-Bus error names from StartDiscovery meaning BlueZ still holds a discovery session for this client: the next scanner poll sends StopDiscovery and then StartDiscovery instead of repeating StartDiscovery.

**Default:**

```json
[
  "org.bluez.Error.InProgress"
]
```

**Values / validation:** list of D-Bus error names (dotted, like an interface name); empty never matches; session restart required.

BlueZ allows one discovery session per D-Bus client and keeps it while the adapter is powered off. Without this
release, a session the app no longer tracks makes every later StartDiscovery fail with InProgress, and the
scanner poll returns no devices. An adapter power-off (Powered=false or PowerState not on) is handled the same
way: the next StartDiscovery after power returns is preceded by StopDiscovery. An empty list restores the plain
retry (StartDiscovery again on the next poll).

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.DISCOVERY_IN_PROGRESS_ERRORS` (CLI `--bluetooth-discovery-scan-discovery-in-progress-errors`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_DISCOVERY_IN_PROGRESS_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-discovery-in-progress-errors`
- **Environment:** `ASHA_DBUS_DISCOVERY_IN_PROGRESS_ERRORS`

### `DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL`

True: an adapter Discovering=false signal does not by itself release the discovery session; the next scanner poll reads Discovering and sends StopDiscovery then StartDiscovery only if discovery really stopped. BlueZ emits that signal for our own StopDiscovery and it arrives after the following StartDiscovery succeeded, so False restarts discovery on every poll. False: the signal always releases the session (StopDiscovery then StartDiscovery on the next poll).

**Default:**

```json
true
```

**Values / validation:** boolean; session restart required.

Neither setting disconnects devices: StopDiscovery only ends this app's scan, and BlueZ never removes
connected devices when a scan ends. Turn this off (`--no-dbus-discovery-verify-stopped-signal` or
`ASHA_DBUS_DISCOVERY_VERIFY_STOPPED_SIGNAL=false`) to restore the previous behaviour, where every
Discovering=false signal releases and restarts discovery.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.DISCOVERY_VERIFY_STOPPED_SIGNAL` (CLI `--bluetooth-discovery-scan-discovery-verify-stopped-signal`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_DISCOVERY_VERIFY_STOPPED_SIGNAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-discovery-verify-stopped-signal`
- **Environment:** `ASHA_DBUS_DISCOVERY_VERIFY_STOPPED_SIGNAL`

### `DBUS.MISSING_OBJECT_ERROR_MARKERS`

Substrings of a D-Bus error name or message meaning the object no longer exists; a cached device/characteristic path is then dropped and resolved again.

**Default:**

```json
[
  "UnknownObject"
]
```

**Values / validation:** list of nonempty NUL-free strings; empty never matches (cached paths are kept); session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.MISSING_OBJECT_ERROR_MARKERS` (CLI `--bluetooth-dbus-missing-object-error-markers`, ENV `ASHA_BLUETOOTH_DBUS_MISSING_OBJECT_ERROR_MARKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-missing-object-error-markers`
- **Environment:** `ASHA_DBUS_MISSING_OBJECT_ERROR_MARKERS`

### `DBUS.STALE_OBJECT_ERROR_MARKERS`

Additional substrings (besides MISSING_OBJECT_ERROR_MARKERS) of a GATT write error name or message that make the characteristic path stale and allow one re-resolution.

**Default:**

```json
[
  "DoesNotExist"
]
```

**Values / validation:** list of nonempty NUL-free strings; empty never matches; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.STALE_OBJECT_ERROR_MARKERS` (CLI `--bluetooth-dbus-stale-object-error-markers`, ENV `ASHA_BLUETOOTH_DBUS_STALE_OBJECT_ERROR_MARKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-stale-object-error-markers`
- **Environment:** `ASHA_DBUS_STALE_OBJECT_ERROR_MARKERS`

### `DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES`

D-Bus error-name endings that report a native GATT read as unsupported (no readback) rather than failed.

**Default:**

```json
[
  "NotSupported"
]
```

**Values / validation:** list of nonempty NUL-free strings; empty never matches; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES` (CLI `--bluetooth-dbus-gatt-read-unsupported-error-suffixes`, ENV `ASHA_BLUETOOTH_DBUS_GATT_READ_UNSUPPORTED_ERROR_SUFFIXES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-gatt-read-unsupported-error-suffixes`
- **Environment:** `ASHA_DBUS_GATT_READ_UNSUPPORTED_ERROR_SUFFIXES`

### `DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES`

D-Bus error-name endings that report a native GATT read as a timeout.

**Default:**

```json
[
  "NoReply",
  "Timeout",
  "TimedOut"
]
```

**Values / validation:** list of nonempty NUL-free strings; empty never matches; session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES` (CLI `--bluetooth-dbus-gatt-read-timeout-error-suffixes`, ENV `ASHA_BLUETOOTH_DBUS_GATT_READ_TIMEOUT_ERROR_SUFFIXES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-gatt-read-timeout-error-suffixes`
- **Environment:** `ASHA_DBUS_GATT_READ_TIMEOUT_ERROR_SUFFIXES`

### `DBUS.PAIR_TIMEOUT_ERROR_MARKERS`

Substrings of a worker Pair error name or message that report the Pair as timed out (per-call reply deadline) instead of re-raising the D-Bus error.

**Default:**

```json
[
  "NoReply"
]
```

**Values / validation:** list of nonempty NUL-free strings; empty never matches; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TIMEOUT_ERROR_MARKERS` (CLI `--bluetooth-pairing-housekeeping-pair-timeout-error-markers`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIR_TIMEOUT_ERROR_MARKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-pair-timeout-error-markers`
- **Environment:** `ASHA_DBUS_PAIR_TIMEOUT_ERROR_MARKERS`

### `DBUS.AGENT_CANCEL_ERROR`

D-Bus error name returned by the exported agent for every authorization request (the authorization policy is deliberately unimplemented), normally org.bluez.Error.Canceled. BlueZ treats it as a user cancel.

**Default:**

```json
"org.bluez.Error.Canceled"
```

**Values / validation:** D-Bus error name; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_CANCEL_ERROR` (CLI `--bluetooth-pairing-agent-agent-cancel-error`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_CANCEL_ERROR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-agent-cancel-error`
- **Environment:** `ASHA_DBUS_AGENT_CANCEL_ERROR`

### `DBUS.WAIT_SAFETY_SLICE_S`

Missed-signal safety slice in seconds for adapter waits in initial-connect and monitor paths; 0 is pure event-driven without slices.

**Default:**

```json
1.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.DBUS.WAIT_SAFETY_SLICE_S` (CLI `--bluetooth-dbus-wait-safety-slice-s`, ENV `ASHA_BLUETOOTH_DBUS_WAIT_SAFETY_SLICE_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--dbus-wait-safety-slice-s`
- **Environment:** `ASHA_DBUS_WAIT_SAFETY_SLICE_S`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


