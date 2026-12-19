# AUDIO Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**65 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Audio-server sinks, loopbacks, channels, latency and module protocol.

### `AUDIO.LAT1`

ASHA-side loopback latency in milliseconds. The configured value is resolved once per session and seeds startup, GTK Reset and the connect reset; valid saved state may restore the running value when persistence is enabled. GTK Apply changes the running latency live when the combiner is active.

**Default:**

```json
34
```

**Values / validation:** integer; minimum 0; maximum 500.

- **Canonical name:** `AUDIO.LATENCY.LAT1` (CLI `--audio-latency-lat1`, ENV `ASHA_AUDIO_LATENCY_LAT1`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-lat1`
- **Environment:** `ASHA_AUDIO_LAT1`

### `AUDIO.LAT2`

Secondary Bluetooth-side loopback latency in milliseconds; 0 is permitted. Same configured/running-value and restoration rules as LAT1.

**Default:**

```json
0
```

**Values / validation:** integer; minimum 0; maximum 500.

- **Canonical name:** `AUDIO.LATENCY.LAT2` (CLI `--audio-latency-lat2`, ENV `ASHA_AUDIO_LATENCY_LAT2`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-lat2`
- **Environment:** `ASHA_AUDIO_LAT2`

### `AUDIO.SINK1`

Name of the ASHA-side null sink the combiner creates; its monitor feeds the loopback into TARGET1.

**Default:**

```json
"asha_null"
```

**Values / validation:** 1..128 letters, digits, "_", "." or "-" (PulseAudio sink-name characters); SINK1, SINK2 and COMB all different and none equal to TARGET1/TARGET2; session restart required.

- **Canonical name:** `AUDIO.ROUTING.SINK1` (CLI `--audio-routing-sink1`, ENV `ASHA_AUDIO_ROUTING_SINK1`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-sink1`
- **Environment:** `ASHA_AUDIO_SINK1`

### `AUDIO.SINK2`

Name of the secondary-side null sink the combiner creates.

**Default:**

```json
"bt_null"
```

**Values / validation:** 1..128 letters, digits, "_", "." or "-" (PulseAudio sink-name characters); SINK1, SINK2 and COMB all different and none equal to TARGET1/TARGET2; session restart required.

- **Canonical name:** `AUDIO.ROUTING.SINK2` (CLI `--audio-routing-sink2`, ENV `ASHA_AUDIO_ROUTING_SINK2`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-sink2`
- **Environment:** `ASHA_AUDIO_SINK2`

### `AUDIO.TARGET1`

Existing server sink that receives the ASHA-side loopback; choose the sink exported by your ASHA process. Matched exactly against `pactl list short sinks`.

**Default:**

```json
"asha_sink"
```

**Values / validation:** existing sink name of 1..255 characters without whitespace, quotes, backslash or control characters; session restart required.

- **Canonical name:** `AUDIO.ROUTING.TARGET1` (CLI `--audio-routing-target1`, ENV `ASHA_AUDIO_ROUTING_TARGET1`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-target1`
- **Environment:** `ASHA_AUDIO_TARGET1`

### `AUDIO.TARGET2`

Existing server sink for the secondary Bluetooth output; use the real sink name, not the displayed description. Matched exactly.

**Default:**

```json
"bt_sink"
```

**Values / validation:** existing sink name of 1..255 characters without whitespace, quotes, backslash or control characters; session restart required.

- **Canonical name:** `AUDIO.ROUTING.TARGET2` (CLI `--audio-routing-target2`, ENV `ASHA_AUDIO_ROUTING_TARGET2`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-target2`
- **Environment:** `ASHA_AUDIO_TARGET2`

### `AUDIO.DESC1`

Human-readable description of the ASHA-side null sink (sent quoted in sink_properties, so spaces are kept).

**Default:**

```json
"ASHA Null"
```

**Values / validation:** 1..128 characters, not blank, without quotes, backslash or control characters (spaces allowed); session restart required.

- **Canonical name:** `AUDIO.ROUTING.DESC1` (CLI `--audio-routing-desc1`, ENV `ASHA_AUDIO_ROUTING_DESC1`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-desc1`
- **Environment:** `ASHA_AUDIO_DESC1`

### `AUDIO.DESC2`

Human-readable description of the secondary-side null sink.

**Default:**

```json
"BT Null"
```

**Values / validation:** 1..128 characters, not blank, without quotes, backslash or control characters (spaces allowed); session restart required.

- **Canonical name:** `AUDIO.ROUTING.DESC2` (CLI `--audio-routing-desc2`, ENV `ASHA_AUDIO_ROUTING_DESC2`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-desc2`
- **Environment:** `ASHA_AUDIO_DESC2`

### `AUDIO.DESC3`

Human-readable description of the combined virtual sink.

**Default:**

```json
"Combined"
```

**Values / validation:** 1..128 characters, not blank, without quotes, backslash or control characters (spaces allowed); session restart required.

- **Canonical name:** `AUDIO.ROUTING.DESC3` (CLI `--audio-routing-desc3`, ENV `ASHA_AUDIO_ROUTING_DESC3`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-desc3`
- **Environment:** `ASHA_AUDIO_DESC3`

### `AUDIO.COMB`

Name of the combined sink the combiner creates and selects as default; separate from DESC3.

**Default:**

```json
"combined_asha"
```

**Values / validation:** 1..128 letters, digits, "_", "." or "-" (PulseAudio sink-name characters); SINK1, SINK2 and COMB all different and none equal to TARGET1/TARGET2; session restart required.

- **Canonical name:** `AUDIO.ROUTING.COMB` (CLI `--audio-routing-comb`, ENV `ASHA_AUDIO_ROUTING_COMB`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-comb`
- **Environment:** `ASHA_AUDIO_COMB`

### `AUDIO.CHAN1`

ASHA-side routing: 'left' passes CHANNEL_MAP_LEFT to the loopback, 'right' CHANNEL_MAP_RIGHT, 'both' passes no channel map.

**Default:**

```json
"both"
```

**Values / validation:** both, left or right; session restart required.

- **Canonical name:** `AUDIO.ROUTING.CHAN1` (CLI `--audio-routing-chan1`, ENV `ASHA_AUDIO_ROUTING_CHAN1`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-chan1`
- **Environment:** `ASHA_AUDIO_CHAN1`

### `AUDIO.CHAN2`

Secondary-side routing with the same meanings as CHAN1.

**Default:**

```json
"both"
```

**Values / validation:** both, left or right; session restart required.

- **Canonical name:** `AUDIO.ROUTING.CHAN2` (CLI `--audio-routing-chan2`, ENV `ASHA_AUDIO_ROUTING_CHAN2`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-chan2`
- **Environment:** `ASHA_AUDIO_CHAN2`

### `AUDIO.MONITOR_INTERVAL`

Seconds between audio-combiner maintenance passes; numeric wrapper is resolved for the running component.

**Default:**

```json
"random:0.8,1.5"
```

**Values / validation:** number; minimum 0.1; maximum 60.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `AUDIO.ROUTING.MONITOR_INTERVAL` (CLI `--audio-routing-monitor-interval`, ENV `ASHA_AUDIO_ROUTING_MONITOR_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-monitor-interval`
- **Environment:** `ASHA_AUDIO_MONITOR_INTERVAL`

### `AUDIO.SINK_WAIT_TIMEOUT`

Seconds allowed to wait for a target sink to appear before setup gives up that wait.

**Default:**

```json
"random:15.0,25.0"
```

**Values / validation:** number; minimum 0.1; maximum 60.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `AUDIO.ROUTING.SINK_WAIT_TIMEOUT` (CLI `--audio-routing-sink-wait-timeout`, ENV `ASHA_AUDIO_ROUTING_SINK_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-sink-wait-timeout`
- **Environment:** `ASHA_AUDIO_SINK_WAIT_TIMEOUT`

### `AUDIO.SINK_POLL_INTERVAL`

Seconds between target-sink presence checks during setup; independent from monitor cadence.

**Default:**

```json
"random:0.3,0.7"
```

**Values / validation:** number; minimum 0.01; maximum 10.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `AUDIO.ROUTING.SINK_POLL_INTERVAL` (CLI `--audio-routing-sink-poll-interval`, ENV `ASHA_AUDIO_ROUTING_SINK_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-sink-poll-interval`
- **Environment:** `ASHA_AUDIO_SINK_POLL_INTERVAL`

### `AUDIO.SINK_TTL`

Seconds to cache sink-list command results; affects how quickly topology changes are observed.

**Default:**

```json
"random:1.5,3.0"
```

**Values / validation:** number; minimum 0.1; maximum 60.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `AUDIO.ROUTING.SINK_TTL` (CLI `--audio-routing-sink-ttl`, ENV `ASHA_AUDIO_ROUTING_SINK_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-sink-ttl`
- **Environment:** `ASHA_AUDIO_SINK_TTL`

### `AUDIO.LOOPBACK_VOLUME`

Optional volume argument for each loopback. Empty (default) omits it: PulseAudio's module-loopback and newer PipeWire reject a 'volume' key and current PipeWire ignores it. Not a GATT byte value.

**Default:**

```json
""
```

**Values / validation:** empty, or 1..16 letters, digits, ".", "%", "+" or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.LOOPBACK_VOLUME` (CLI `--audio-routing-loopback-volume`, ENV `ASHA_AUDIO_ROUTING_LOOPBACK_VOLUME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-loopback-volume`
- **Environment:** `ASHA_AUDIO_LOOPBACK_VOLUME`

### `AUDIO.PACTL_CMD`

Executable name/path for pactl; one string executable, with operation arguments supplied separately. Used by the audio combiner and the lock's leftover-module cleanup. Requires a compatible audio server.

**Default:**

```json
"pactl"
```

**Values / validation:** nonempty string without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_CMD` (CLI `--audio-routing-pactl-cmd`, ENV `ASHA_AUDIO_ROUTING_PACTL_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-cmd`
- **Environment:** `ASHA_AUDIO_PACTL_CMD`

### `AUDIO.MODULE_NULL_SINK`

Audio-server module name for each null sink; internal protocol token, normally module-null-sink.

**Default:**

```json
"module-null-sink"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.MODULE_NULL_SINK` (CLI `--audio-routing-module-null-sink`, ENV `ASHA_AUDIO_ROUTING_MODULE_NULL_SINK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-module-null-sink`
- **Environment:** `ASHA_AUDIO_MODULE_NULL_SINK`

### `AUDIO.MODULE_LOOPBACK`

Module name used to route each null-sink monitor to its real target.

**Default:**

```json
"module-loopback"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.MODULE_LOOPBACK` (CLI `--audio-routing-module-loopback`, ENV `ASHA_AUDIO_ROUTING_MODULE_LOOPBACK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-module-loopback`
- **Environment:** `ASHA_AUDIO_MODULE_LOOPBACK`

### `AUDIO.MODULE_COMBINE_SINK`

Module name used for the aggregate sink; server must support the configured module and parameters.

**Default:**

```json
"module-combine-sink"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.MODULE_COMBINE_SINK` (CLI `--audio-routing-module-combine-sink`, ENV `ASHA_AUDIO_ROUTING_MODULE_COMBINE_SINK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-module-combine-sink`
- **Environment:** `ASHA_AUDIO_MODULE_COMBINE_SINK`

### `AUDIO.CHANNEL_MAP_LEFT`

Channel map passed to the loopback for 'left' routing, duplicating the left channel by default.

**Default:**

```json
"front-left,front-left"
```

**Values / validation:** 1..32 comma-separated channel positions of a-z, 0-9 and "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.CHANNEL_MAP_LEFT` (CLI `--audio-routing-channel-map-left`, ENV `ASHA_AUDIO_ROUTING_CHANNEL_MAP_LEFT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-channel-map-left`
- **Environment:** `ASHA_AUDIO_CHANNEL_MAP_LEFT`

### `AUDIO.CHANNEL_MAP_RIGHT`

Channel map passed to the loopback for 'right' routing, duplicating the right channel by default.

**Default:**

```json
"front-right,front-right"
```

**Values / validation:** 1..32 comma-separated channel positions of a-z, 0-9 and "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.CHANNEL_MAP_RIGHT` (CLI `--audio-routing-channel-map-right`, ENV `ASHA_AUDIO_ROUTING_CHANNEL_MAP_RIGHT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-channel-map-right`
- **Environment:** `ASHA_AUDIO_CHANNEL_MAP_RIGHT`

### `AUDIO.JOIN_TIMEOUT`

Seconds to wait for audio monitor shutdown; does not promise that an unresponsive thread has exited.

**Default:**

```json
"random:1.5,3.0"
```

**Values / validation:** number; minimum 0.1; maximum 60.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `AUDIO.ROUTING.JOIN_TIMEOUT` (CLI `--audio-routing-join-timeout`, ENV `ASHA_AUDIO_ROUTING_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-join-timeout`
- **Environment:** `ASHA_AUDIO_JOIN_TIMEOUT`

### `AUDIO.SAVE_ON_APPLY`

True requests JSON saving after changed combiner latency, including automatic changes; False suppresses these apply-triggered saves. Persistence gates still apply; final shutdown save is a separate path.

**Default:**

```json
true
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `PERSISTENCE.SAVE.SAVE_ON_APPLY` (CLI `--persistence-save-save-on-apply`, ENV `ASHA_PERSISTENCE_SAVE_SAVE_ON_APPLY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-save-on-apply`
- **Environment:** `ASHA_AUDIO_SAVE_ON_APPLY`

### `AUDIO.RESET_LATENCY_ON_RECONNECT`

True resets latency on EVERY DeviceConnected event, including initial/additional connections, not only reconnection. False keeps the current latencies on those events. Resets to the configured LAT1/LAT2.

**Default:**

```json
false
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `AUDIO.LATENCY.RESET_LATENCY_ON_RECONNECT` (CLI `--audio-latency-reset-latency-on-reconnect`, ENV `ASHA_AUDIO_LATENCY_RESET_LATENCY_ON_RECONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-reset-latency-on-reconnect`
- **Environment:** `ASHA_AUDIO_RESET_LATENCY_ON_RECONNECT`

### `AUDIO.ENABLED`

True uses the real audio combiner; False uses the unsupported/null latency backend and hides ordinary GTK latency controls. Manual GTK GATT remains independent.

**Default:**

```json
true
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `AUDIO.ROUTING.ENABLED` (CLI `--audio-routing-enabled`, ENV `ASHA_AUDIO_ROUTING_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-enabled`
- **Environment:** `ASHA_AUDIO_ENABLED`

### `AUDIO.ZOMBIE_CLEANUP_INTERVAL`

Seconds between checks for stale application audio modules; not a process-kill or radio-recovery interval.

**Default:**

```json
30.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `AUDIO.ROUTING.ZOMBIE_CLEANUP_INTERVAL` (CLI `--audio-routing-zombie-cleanup-interval`, ENV `ASHA_AUDIO_ROUTING_ZOMBIE_CLEANUP_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-zombie-cleanup-interval`
- **Environment:** `ASHA_AUDIO_ZOMBIE_CLEANUP_INTERVAL`

### `AUDIO.DEFAULT_SINK_TTL`

Seconds to cache the audio server's default-sink query; 0 forces a fresh query.

**Default:**

```json
0
```

**Values / validation:** integer 0..int(threading.TIMEOUT_MAX).

- **Canonical name:** `AUDIO.ROUTING.DEFAULT_SINK_TTL` (CLI `--audio-routing-default-sink-ttl`, ENV `ASHA_AUDIO_ROUTING_DEFAULT_SINK_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-default-sink-ttl`
- **Environment:** `ASHA_AUDIO_DEFAULT_SINK_TTL`

### `AUDIO.PACTL_LOAD_MODULE`

argv tokens for loading a module; module name and parameters are appended by the caller.

**Default:**

```json
[
 "load-module"
]
```

**Values / validation:** nonempty list of nonblank strings without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_LOAD_MODULE` (CLI `--audio-routing-pactl-load-module`, ENV `ASHA_AUDIO_ROUTING_PACTL_LOAD_MODULE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-load-module`
- **Environment:** `ASHA_AUDIO_PACTL_LOAD_MODULE`

### `AUDIO.PACTL_UNLOAD_MODULE`

argv tokens for unloading a module; its numeric ID is appended.

**Default:**

```json
[
 "unload-module"
]
```

**Values / validation:** list.

- **Canonical name:** `AUDIO.ROUTING.PACTL_UNLOAD_MODULE` (CLI `--audio-routing-pactl-unload-module`, ENV `ASHA_AUDIO_ROUTING_PACTL_UNLOAD_MODULE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-unload-module`
- **Environment:** `ASHA_AUDIO_PACTL_UNLOAD_MODULE`

### `AUDIO.PACTL_LIST_SHORT_SINKS`

argv tokens for a machine-readable short sink listing; parser expects compatible pactl output.

**Default:**

```json
[
 "list",
 "short",
 "sinks"
]
```

**Values / validation:** nonempty list of nonblank strings without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_LIST_SHORT_SINKS` (CLI `--audio-routing-pactl-list-short-sinks`, ENV `ASHA_AUDIO_ROUTING_PACTL_LIST_SHORT_SINKS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-list-short-sinks`
- **Environment:** `ASHA_AUDIO_PACTL_LIST_SHORT_SINKS`

### `AUDIO.PACTL_LIST_SHORT_MODULES`

argv tokens for the short module listing used to find/manage application modules.

**Default:**

```json
[
 "list",
 "short",
 "modules"
]
```

**Values / validation:** nonempty list of nonblank strings without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_LIST_SHORT_MODULES` (CLI `--audio-routing-pactl-list-short-modules`, ENV `ASHA_AUDIO_ROUTING_PACTL_LIST_SHORT_MODULES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-list-short-modules`
- **Environment:** `ASHA_AUDIO_PACTL_LIST_SHORT_MODULES`

### `AUDIO.PACTL_GET_DEFAULT_SINK`

argv tokens for querying the current default sink identifier.

**Default:**

```json
[
 "get-default-sink"
]
```

**Values / validation:** nonempty list of nonblank strings without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_GET_DEFAULT_SINK` (CLI `--audio-routing-pactl-get-default-sink`, ENV `ASHA_AUDIO_ROUTING_PACTL_GET_DEFAULT_SINK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-get-default-sink`
- **Environment:** `ASHA_AUDIO_PACTL_GET_DEFAULT_SINK`

### `AUDIO.PACTL_SET_DEFAULT_SINK`

argv tokens for selecting a default sink; sink identifier is appended.

**Default:**

```json
[
 "set-default-sink"
]
```

**Values / validation:** nonempty list of nonblank strings without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SET_DEFAULT_SINK` (CLI `--audio-routing-pactl-set-default-sink`, ENV `ASHA_AUDIO_ROUTING_PACTL_SET_DEFAULT_SINK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-set-default-sink`
- **Environment:** `ASHA_AUDIO_PACTL_SET_DEFAULT_SINK`

### `AUDIO.PACTL_GET_SINK_VOLUME`

argv tokens for retrieving server sink volume; REGEX.VOLUME_PERCENT parses the output.

**Default:**

```json
[
 "get-sink-volume"
]
```

**Values / validation:** nonempty list of nonblank strings without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_GET_SINK_VOLUME` (CLI `--audio-routing-pactl-get-sink-volume`, ENV `ASHA_AUDIO_ROUTING_PACTL_GET_SINK_VOLUME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-get-sink-volume`
- **Environment:** `ASHA_AUDIO_PACTL_GET_SINK_VOLUME`

### `AUDIO.PACTL_SET_SINK_VOLUME`

argv tokens for setting server sink volume; unrelated to Bluetooth characteristic writes.

**Default:**

```json
[
 "set-sink-volume"
]
```

**Values / validation:** nonempty list of nonblank strings without NUL; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SET_SINK_VOLUME` (CLI `--audio-routing-pactl-set-sink-volume`, ENV `ASHA_AUDIO_ROUTING_PACTL_SET_SINK_VOLUME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-set-sink-volume`
- **Environment:** `ASHA_AUDIO_PACTL_SET_SINK_VOLUME`

### `AUDIO.PACTL_SINK_PARAM_SOURCE`

Module parameter name for the loopback's input source; wire syntax token.

**Default:**

```json
"source"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_SOURCE` (CLI `--audio-routing-pactl-sink-param-source`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_SOURCE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-source`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_SOURCE`

### `AUDIO.PACTL_SINK_PARAM_SINK`

Module parameter name for the loopback's destination sink.

**Default:**

```json
"sink"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_SINK` (CLI `--audio-routing-pactl-sink-param-sink`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_SINK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-sink`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_SINK`

### `AUDIO.PACTL_SINK_PARAM_LATENCY_MSEC`

Module parameter name for requested loopback latency, expressed in milliseconds.

**Default:**

```json
"latency_msec"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_LATENCY_MSEC` (CLI `--audio-routing-pactl-sink-param-latency-msec`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_LATENCY_MSEC`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-latency-msec`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_LATENCY_MSEC`

### `AUDIO.PACTL_SINK_PARAM_VOLUME`

Module parameter name for loopback gain; value comes from LOOPBACK_VOLUME.

**Default:**

```json
"volume"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_VOLUME` (CLI `--audio-routing-pactl-sink-param-volume`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_VOLUME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-volume`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_VOLUME`

### `AUDIO.PACTL_SINK_PARAM_CHANNEL_MAP`

Module parameter name for the channel-map string used by left/right routing.

**Default:**

```json
"channel_map"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_CHANNEL_MAP` (CLI `--audio-routing-pactl-sink-param-channel-map`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_CHANNEL_MAP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-channel-map`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_CHANNEL_MAP`

### `AUDIO.PACTL_SINK_PARAM_SINK_NAME`

Module parameter name assigning a virtual sink its server identifier; also matched by zombie-module cleanup.

**Default:**

```json
"sink_name"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_SINK_NAME` (CLI `--audio-routing-pactl-sink-param-sink-name`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_SINK_NAME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-sink-name`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_SINK_NAME`

### `AUDIO.PACTL_SINK_PARAM_SLAVES`

Combine-module parameter name for its member sinks; not a command to mutate members in-place.

**Default:**

```json
"slaves"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_SLAVES` (CLI `--audio-routing-pactl-sink-param-slaves`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_SLAVES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-slaves`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_SLAVES`

### `AUDIO.PACTL_SINK_PARAM_DESCRIPTION`

Property key assigning the human-readable sink description.

**Default:**

```json
"device.description"
```

**Values / validation:** one token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_DESCRIPTION` (CLI `--audio-routing-pactl-sink-param-description`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_DESCRIPTION`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-description`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_DESCRIPTION`

### `AUDIO.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX`

Suffix appended to a sink identifier to obtain its monitor source, normally '.monitor'.

**Default:**

```json
".monitor"
```

**Values / validation:** nonempty token of letters, digits, "_", "." or "-"; session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX` (CLI `--audio-routing-pactl-sink-param-source-monitor-suffix`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-source-monitor-suffix`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX`

### `AUDIO.PACTL_SINK_PARAM_VOLUME_SUFFIX`

Suffix appended to percentage volume text passed to pactl, normally '%'.

**Default:**

```json
"%"
```

**Values / validation:** 0..8 characters of letters, digits, "%", "." or "-" (empty allowed); session restart required.

- **Canonical name:** `AUDIO.ROUTING.PACTL_SINK_PARAM_VOLUME_SUFFIX` (CLI `--audio-routing-pactl-sink-param-volume-suffix`, ENV `ASHA_AUDIO_ROUTING_PACTL_SINK_PARAM_VOLUME_SUFFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-pactl-sink-param-volume-suffix`
- **Environment:** `ASHA_AUDIO_PACTL_SINK_PARAM_VOLUME_SUFFIX`

### `AUDIO.BACKEND`

Audio routing backend: legacy (pactl subprocess), native-preferred (native PipeWire with configured fallback), or native-only (refuse instead of falling back).

**Default:**

```json
"legacy"
```

**Values / validation:** string; choices legacy, native-preferred, native-only. Session restart required.

- **Canonical name:** `AUDIO.BACKEND.MODE` (CLI `--audio-backend-mode`, ENV `ASHA_AUDIO_BACKEND_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-backend`
- **Environment:** `ASHA_AUDIO_BACKEND`

### `AUDIO.NATIVE_FALLBACK_POLICY`

Fallback behavior for native-preferred when native initialization fails: once logs one session fallback, fail refuses with audio routing disabled.

**Default:**

```json
"once"
```

**Values / validation:** string; choices once, fail. Session restart required.

- **Canonical name:** `AUDIO.BACKEND.FALLBACK_POLICY` (CLI `--audio-backend-fallback-policy`, ENV `ASHA_AUDIO_BACKEND_FALLBACK_POLICY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-native-fallback-policy`
- **Environment:** `ASHA_AUDIO_NATIVE_FALLBACK_POLICY`

### `AUDIO.ROUTING_MODE`

Channel routing mode: legacy keeps configured CHAN1/CHAN2, combined sends both channels to both sides, separate routes left to target 1 and right to target 2.

**Default:**

```json
"legacy"
```

**Values / validation:** string; choices legacy, combined, separate. Session restart required.

- **Canonical name:** `AUDIO.ROUTING.MODE` (CLI `--audio-routing-mode`, ENV `ASHA_AUDIO_ROUTING_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-routing-mode`
- **Environment:** `ASHA_AUDIO_ROUTING_MODE`

### `AUDIO.TARGET1_MODE`

How routing target 1 resolves: name (exact legacy match), description, default (server default sink), or auto (prefer ASHA sink nodes, then default).

**Default:**

```json
"name"
```

**Values / validation:** string; choices name, description, default, auto. Session restart required.

- **Canonical name:** `AUDIO.ROUTING.TARGET1_MODE` (CLI `--audio-routing-target1-mode`, ENV `ASHA_AUDIO_ROUTING_TARGET1_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-target1-mode`
- **Environment:** `ASHA_AUDIO_TARGET1_MODE`

### `AUDIO.TARGET2_MODE`

How routing target 2 resolves: name (exact legacy match), description, default (server default sink), or auto (prefer ASHA sink nodes, then default).

**Default:**

```json
"name"
```

**Values / validation:** string; choices name, description, default, auto. Session restart required.

- **Canonical name:** `AUDIO.ROUTING.TARGET2_MODE` (CLI `--audio-routing-target2-mode`, ENV `ASHA_AUDIO_ROUTING_TARGET2_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-target2-mode`
- **Environment:** `ASHA_AUDIO_TARGET2_MODE`

### `AUDIO.START_MIN_SIDES`

How many routing sides the combined start requires: 1 keeps the ASHA side required and side 2 best-effort; 2 requires both.

**Default:**

```json
1
```

**Values / validation:** integer 1..2. Session restart required.

- **Canonical name:** `AUDIO.ROUTING.START_MIN_SIDES` (CLI `--audio-routing-start-min-sides`, ENV `ASHA_AUDIO_ROUTING_START_MIN_SIDES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-start-min-sides`
- **Environment:** `ASHA_AUDIO_START_MIN_SIDES`

### `AUDIO.START_CONCURRENT`

Use concurrent per-side start/stop/monitor workers for dual-device routing; false restores sequential legacy ordering.

**Default:**

```json
true
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `AUDIO.ROUTING.START_CONCURRENT` (CLI `--audio-routing-start-concurrent`, ENV `ASHA_AUDIO_ROUTING_START_CONCURRENT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-start-concurrent`
- **Environment:** `ASHA_AUDIO_START_CONCURRENT`

### `AUDIO.ROUTING_RECONCILE_INTERVAL`

Seconds between routing reconciliation checks; stale resolutions are re-evaluated without silently redirecting active routing.

**Default:**

```json
30.0
```

**Values / validation:** number; minimum 0.1; maximum 3600.0. Session restart required.

- **Canonical name:** `AUDIO.ROUTING.RECONCILE_INTERVAL` (CLI `--audio-routing-reconcile_interval`, ENV `ASHA_AUDIO_ROUTING_RECONCILE_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-routing_reconcile_interval`
- **Environment:** `ASHA_AUDIO_ROUTING_RECONCILE_INTERVAL`

### `AUDIO.ZOMBIE_RECONCILE_INTERVAL`

Seconds between checks that reap foreign combiner loopback/null-sink/combine-sink modules referencing the topology names.

**Default:**

```json
30.0
```

**Values / validation:** number; minimum 0.1; maximum 3600.0. Session restart required.

- **Canonical name:** `AUDIO.ROUTING.ZOMBIE_RECONCILE_INTERVAL` (CLI `--audio-routing-zombie_reconcile_interval`, ENV `ASHA_AUDIO_ROUTING_ZOMBIE_RECONCILE_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--audio-zombie_reconcile_interval`
- **Environment:** `ASHA_AUDIO_ZOMBIE_RECONCILE_INTERVAL`

### `AUDIO.DUAL_BARRIER`

Combined-output forwarding barrier: strict waits for both branches, independent gates each branch independently, off disables branch gating.

**Default:**

```json
"strict"
```

**Values / validation:** string; choices strict, independent, off. Session restart required.

- **Canonical name:** `AUDIO.DUAL_BARRIER` (CLI `--dual-barrier`, ENV `ASHA_AUDIO_DUAL_BARRIER`)
- **CLI:** `--dual-barrier`
- **Environment:** `ASHA_AUDIO_DUAL_BARRIER`

### `AUDIO.OUTPUT_VOLUME_MODE`

Combined-output physical volume mode: auto (verified hardware when both targets agree, else software), hardware, software, or system.

**Default:**

```json
"software"
```

**Values / validation:** string; choices auto, hardware, software, system. Session restart required.

- **Canonical name:** `AUDIO.OUTPUT_VOLUME_MODE` (CLI `--output-volume-mode`, ENV `ASHA_AUDIO_OUTPUT_VOLUME_MODE`)
- **CLI:** `--output-volume-mode`
- **Environment:** `ASHA_AUDIO_OUTPUT_VOLUME_MODE`

### `AUDIO.OUTPUT_VOLUME_DEFAULT`

Default percent applied when the routing topology is (re)materialized.

**Default:**

```json
100
```

**Values / validation:** integer 0..150. live changes apply without restart.

- **Canonical name:** `AUDIO.OUTPUT_VOLUME_DEFAULT` (CLI `--output-volume-default`, ENV `ASHA_AUDIO_OUTPUT_VOLUME_DEFAULT`)
- **CLI:** `--output-volume-default`
- **Environment:** `ASHA_AUDIO_OUTPUT_VOLUME_DEFAULT`

### `AUDIO.PIPEWIRE_CALL_TIMEOUT_S`

Per-call answer deadline in seconds for the native PipeWire backend; 0 waits indefinitely until shutdown tears the channel down.

**Default:**

```json
30.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `AUDIO.PIPEWIRE_CALL_TIMEOUT_S` (CLI `--audio-pipewire-call-timeout-s`, ENV `ASHA_AUDIO_PIPEWIRE_CALL_TIMEOUT_S`)
- **CLI:** `--audio-pipewire-call-timeout-s`
- **Environment:** `ASHA_AUDIO_PIPEWIRE_CALL_TIMEOUT_S`

### `AUDIO.PULSE_BACKOFF_CAP_S`

Backoff cap in seconds for respawning the pactl subscribe process; 0 allows unbounded doubling (still sliced by shutdown).

**Default:**

```json
8.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `AUDIO.PULSE_BACKOFF_CAP_S` (CLI `--audio-pulse-backoff-cap-s`, ENV `ASHA_AUDIO_PULSE_BACKOFF_CAP_S`)
- **CLI:** `--audio-pulse-backoff-cap-s`
- **Environment:** `ASHA_AUDIO_PULSE_BACKOFF_CAP_S`

### `AUDIO.COMBINER_ENABLED`

Enable the audio combiner/dual-output topology; off holds the forwarding gates at startup and leaves the GUI toggle available.

**Default:**

```json
false
```

**Values / validation:** True / False. live changes apply without restart.

- **Canonical name:** `AUDIO.COMBINER_ENABLED` (CLI `--audio-combiner-enabled`, ENV `ASHA_AUDIO_COMBINER_ENABLED`)
- **CLI:** `--audio-combiner-enabled`
- **Environment:** `ASHA_AUDIO_COMBINER_ENABLED`

### `AUDIO.COMBINER_TAKE_DEFAULT`

When the combiner starts, move the session default sink to the combined sink and restore the remembered prior default when topology stops.

**Default:**

```json
true
```

**Values / validation:** True / False. live changes apply without restart.

- **Canonical name:** `AUDIO.COMBINER_TAKE_DEFAULT` (CLI `--audio-combiner-take-default`, ENV `ASHA_AUDIO_COMBINER_TAKE_DEFAULT`)
- **CLI:** `--audio-combiner-take-default`
- **Environment:** `ASHA_AUDIO_COMBINER_TAKE_DEFAULT`

### `AUDIO.SHARING_ENABLED`

Enable configurable ASHA sink sharing; toggles drive the routing-gate hold/release.

**Default:**

```json
true
```

**Values / validation:** True / False. live changes apply without restart.

- **Canonical name:** `AUDIO.SHARING_ENABLED` (CLI `--audio-sharing-enabled`, ENV `ASHA_AUDIO_SHARING_ENABLED`)
- **CLI:** `--audio-sharing-enabled`
- **Environment:** `ASHA_AUDIO_SHARING_ENABLED`

### `AUDIO.SHARING_COUNT`

Configured number of shared routing sides (1..2); larger requests are rejected explicitly rather than truncated.

**Default:**

```json
2
```

**Values / validation:** integer 1..2. live changes apply without restart.

- **Canonical name:** `AUDIO.SHARING_COUNT` (CLI `--audio-sharing-count`, ENV `ASHA_AUDIO_SHARING_COUNT`)
- **CLI:** `--audio-sharing-count`
- **Environment:** `ASHA_AUDIO_SHARING_COUNT`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

## Routing backends, dual-device lifecycle, and routing modes

The ten settings (registry keys; canonical hierarchical
spellings in `config.example.json`):

| Key | Default | Choices / range | Meaning |
| --- | --- | --- | --- |
| `AUDIO.BACKEND` | `legacy` | legacy, native-preferred, native-only | The audio routing backend. `legacy` runs the pactl subprocess backend (wire-identical to legacy); `native-preferred` tries the native PipeWire backend once per session and falls back per `AUDIO.NATIVE_FALLBACK_POLICY`; `native-only` refuses instead of falling back. Per-operation failures are NEVER silently switched. |
| `AUDIO.NATIVE_FALLBACK_POLICY` | `once` | once, fail | What `native-preferred` does when the native backend cannot initialize: One logged fallback for the whole session, or a hard refusal (audio routing disabled, no retry loop). |
| `AUDIO.ROUTING_MODE` | `legacy` | legacy, combined, separate | How channels map onto the two routing sides. `legacy` keeps the configured `AUDIO.CHAN1`/`CHAN2`; `combined` sends both channels to both sides; `separate` routes the left channel to target 1 and the right channel to target 2 (the existing channel_map mechanism — codec-independent: This layer routes PCM only, G.722 stays the ASHA sink application's transmission codec). |
| `AUDIO.TARGET1_MODE` | `name` | name, description, default, auto | How routing target 1 is resolved (`AUDIO.TARGET1` is the name/description value). `name` = the legacy exact match; `description` matches the sink description; `default` follows the server default sink; `auto` prefers the ASHA sink nodes (`asha_*`), then the default. A live resolution is never silently redirected: A change is logged and only happens after the previous sink vanished or the server restarted. |
| `AUDIO.TARGET2_MODE` | `name` | name, description, default, auto | Same, for target 2 (`AUDIO.TARGET2`). |
| `AUDIO.START_MIN_SIDES` | `1` | 1..2 | How many routing sides the combined start requires. `1` keeps the legacy contract (the ASHA side is required, side 2 is best-effort); `2` requires both. |
| `AUDIO.START_CONCURRENT` | `true` | bool | The concurrent dual-device start/stop/monitor paths: One thread per routing side, per-side backends, per-side outcomes and recovery (a failing side never tears down the healthy one). `false` restores the sequential legacy ordering. |
| `GTK.DESIGN` | `original` | original, legacy | The GUI window design: `original` is the ported C++ PipeWire GUI design (fixed left/right device widgets, per-side name/battery/RSSI/volume, 500 ms throttled sliders); `legacy` keeps the legacy Rust window. Both share the one services backend and the close/reopen guarantees. |
| `GTK.ORIGINAL_VOLUME_THROTTLE_MS` | `500` | 0..5000 | The original design's slider-event coalescing window (the C++ `PendingEvent` value). |
| `APP.DEVICE_LIFECYCLE_LOG` | `false` | bool | Log the per-device lifecycle summary line whenever it changes. |

The dual-device lifecycle, per-device identity resolution and the
per-side recovery records are described in
[AUDIO_PIPELINE.md](../AUDIO_PIPELINE.md); the original C++ GUI
reference stays in `native/asha_pipewire_sink/gui/`.
