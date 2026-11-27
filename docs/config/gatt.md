# GATT Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**16 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Automatic writes, separate from GTK.GATT and its connection cache.

A new ASHA device connection invalidates the outstanding reattempts of every one-shot sequence started under the previous connection set: remaining repetitions (Frequency_int pokes) stop before their next poke and a pending RETRY.VOLUME_* retry loop ends at its next cancellation check, because those attempts were decided for the previous connection set. The poke already in flight is never recalled, sequences started after the new connection run normally, and the one-shot flag's own lifecycle (per device-connection session re-arm boundaries) is unchanged.

The poke byte also follows the user: the last volume requested through the GTK GATT volume entry (the ManualGattTrigger request, recorded at request time regardless of the manual write's outcome) overrides GATT.VOLUME_VALUE / GATT.VOLUME_SEC_VALUE for every subsequent poke of this trigger, both device roles, with the UUID selection unchanged. A later request replaces the byte; with no request the configured values apply byte-identically. The same requested byte feeds the next ASHA sink launch converted with the exact two's-complement inverse (see ASHA.SINK_VOLUME), so the trigger write and the sink --volume stay consistent with what was requested through the GTK UI.

### `GATT.ALLOW`

True permits the automatic state-change GATT sequence subject to STREAMING, live-sink, devices and clean-state/one-shot gates. False suppresses that automatic sequence; manual GTK ALLOW is independent. Frozen GattManagerSettings; session restart.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.GATT.TRIGGER.ALLOW` (CLI `--bluetooth-gatt-trigger-allow`, ENV `ASHA_BLUETOOTH_GATT_TRIGGER_ALLOW`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-allow`
- **Environment:** `ASHA_GATT_ALLOW`

### `GATT.VOLUME_ID`

Primary automatic characteristic UUID. Existing nested JSON GATT.Volume.ID alias wins over flat spelling within JSON only; ENV/CLI override both. Not the independent GTK manual UUID.

**Default:**

```json
"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.GATT.CHARACTERISTIC.VOLUME_ID` (CLI `--bluetooth-gatt-characteristic-volume-id`, ENV `ASHA_BLUETOOTH_GATT_CHARACTERISTIC_VOLUME_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-volume-id`
- **Environment:** `ASHA_GATT_VOLUME_ID`

### `GATT.VOLUME_VALUE`

Primary automatic hex write value, default '0xff'; also initial editable GTK entry text. Nested JSON GATT.Volume.Value has file-tier priority. Physical meaning belongs to the target characteristic. Checked at preflight/bootstrap even when the ENV.GATT_VOLUME_OVERRIDE_KEY override replaces it; not stripped. Session restart. Phase52 precedence: the post-connect write re-asserts the session's LAST APPLIED volume (a GTK manual write, an earlier post-connect write, or the seeded ASHA.SINK_VOLUME under ASHA.STARTUP_VOLUME_ENABLED — one source of truth with the sink stream volume); this value is the fallback when no history exists at all. A static value different from the sink's volume can no longer fight the user's last choice on every reconnect.

**Default:**

```json
"0xff"
```

**Values / validation:** one hex byte 00..FF: two hex digits (either case), optional 0x/0X prefix.

- **Canonical name:** `ASHA.VOLUME.GATT.VOLUME_VALUE` (CLI `--asha-volume-gatt-volume-value`, ENV `ASHA_ASHA_VOLUME_GATT_VOLUME_VALUE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-volume-value`
- **Environment:** `ASHA_GATT_VOLUME_VALUE`

### `GATT.VOLUME_SEC_ID`

Secondary automatic characteristic UUID; also used by existing secondary reconnect-write policy. Nested JSON GATT.Volume_Sec.ID has file-tier priority.

**Default:**

```json
"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"
```

**Values / validation:** 16-bit, 32-bit or canonical 128-bit Bluetooth UUID.

- **Canonical name:** `BLUETOOTH.GATT.CHARACTERISTIC.VOLUME_SEC_ID` (CLI `--bluetooth-gatt-characteristic-volume-sec-id`, ENV `ASHA_BLUETOOTH_GATT_CHARACTERISTIC_VOLUME_SEC_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-volume-sec-id`
- **Environment:** `ASHA_GATT_VOLUME_SEC_ID`

### `GATT.MIC_VOLUME_ID`

The microphone-volume characteristic UUID the original-design window's microphone sliders write (the reference C++ `EXTERNAL_VOLUME`): the left/primary device's slider writes the 0..255 byte here. A plain write (not a command-type write), dispatched off the GUI thread with the `GTK.GATT.WRITE_TIMEOUT` timeout; a device without the characteristic simply reports a failed write.

**Default:**

```json
"f3f594f9-e210-48f3-85e2-4b0cf235a9d3"
```

**Values / validation:** UUID text (NUL-free); session restart required.

- **Canonical name:** `BLUETOOTH.GATT.MIC_VOLUME_ID` (CLI `--bluetooth-gatt-mic-volume-id`, ENV `ASHA_BLUETOOTH_GATT_MIC_VOLUME_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-mic-volume-id`
- **Environment:** `ASHA_GATT_MIC_VOLUME_ID`
- **Change class:** session_restart

### `GATT.MIC_VOLUME_SEC_ID`

The `GATT.MIC_VOLUME_ID` counterpart for the right/secondary device's microphone slider.

**Default:**

```json
"f3f594f9-e210-48f3-85e2-4b0cf235a9d3"
```

**Values / validation:** UUID text (NUL-free); session restart required.

- **Canonical name:** `BLUETOOTH.GATT.MIC_VOLUME_SEC_ID` (CLI `--bluetooth-gatt-mic-volume-sec-id`, ENV `ASHA_BLUETOOTH_GATT_MIC_VOLUME_SEC_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-mic-volume-sec-id`
- **Environment:** `ASHA_GATT_MIC_VOLUME_SEC_ID`
- **Change class:** session_restart

### `GATT.VOLUME_SEC_VALUE`

Secondary automatic hex write value; per-device/loudness selection can override on existing effective-volume paths. Nested GATT.Volume_Sec.Value has file-tier priority. Checked at preflight/bootstrap even when the ENV.GATT_VOLUME_OVERRIDE_KEY override replaces it; not stripped. Session restart.

**Default:**

```json
"0xff"
```

**Values / validation:** one hex byte 00..FF: two hex digits (either case), optional 0x/0X prefix.

- **Canonical name:** `ASHA.VOLUME.GATT.VOLUME_SEC_VALUE` (CLI `--asha-volume-gatt-volume-sec-value`, ENV `ASHA_ASHA_VOLUME_GATT_VOLUME_SEC_VALUE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-volume-sec-value`
- **Environment:** `ASHA_GATT_VOLUME_SEC_VALUE`

### `GATT.TRIGGER_MODE`

'increment' waits duration * repetition number; other values such as 'fixed'/'constant' use a constant wait in automatic sequence code. Unlike GTK's enum, automatic mode is not restricted to two strings, but a blank, multiline or NUL-bearing value is rejected at preflight. Frozen GattManagerSettings; session restart.

**Default:**

```json
"increment"
```

**Values / validation:** string; nonblank single line.

- **Canonical name:** `BLUETOOTH.GATT.TRIGGER.TRIGGER_MODE` (CLI `--bluetooth-gatt-trigger-trigger-mode`, ENV `ASHA_BLUETOOTH_GATT_TRIGGER_TRIGGER_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-trigger-mode`
- **Environment:** `ASHA_GATT_TRIGGER_MODE`

### `GATT.TRIGGER_DURATION`

Nonnegative seconds of pre-write waiting; 0 adds no delay. Increment mode with 0.3 and three writes waits 0.3, 0.6, 0.9 seconds (1.8 total plus write time); fixed mode waits 0.3 each. In increment mode duration * FREQUENCY_INT must not exceed the platform wait maximum. Frozen GattManagerSettings; session restart.

**Default:**

```json
0.3
```

**Values / validation:** number 0..threading.TIMEOUT_MAX; in increment mode TRIGGER_DURATION x FREQUENCY_INT must also stay within threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.GATT.TRIGGER.TRIGGER_DURATION` (CLI `--bluetooth-gatt-trigger-trigger-duration`, ENV `ASHA_BLUETOOTH_GATT_TRIGGER_TRIGGER_DURATION`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-trigger-duration`
- **Environment:** `ASHA_GATT_TRIGGER_DURATION`

### `GATT.FREQUENCY_INT`

Automatic repetitions per device, NOT Hertz. Default 3; 0 performs no sequence iterations (use ALLOW=False for the explicit enable gate). An unconfirmed result stops later repetitions. Independent from GTK manual count. Session restart.

**Default:**

```json
3
```

**Values / validation:** integer; minimum 0.

- **Canonical name:** `BLUETOOTH.GATT.TRIGGER.FREQUENCY_INT` (CLI `--bluetooth-gatt-trigger-frequency-int`, ENV `ASHA_BLUETOOTH_GATT_TRIGGER_FREQUENCY_INT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-frequency-int`
- **Environment:** `ASHA_GATT_FREQUENCY_INT`

### `GATT.PER_DEVICE_VOLUME`

True allows remembered per-MAC volume on existing effective-volume paths; False uses class-configured values instead. APP.LOUDNESS can prioritize class value; this switch does not erase remembered values or alter explicit GTK writes. DeviceManager still stores set_vol values when False; only get_vol's remembered-volume lookup is disabled. Frozen DeviceCapacitySettings; session restart.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.VOLUME.GATT.PER_DEVICE_VOLUME` (CLI `--asha-volume-gatt-per-device-volume`, ENV `ASHA_ASHA_VOLUME_GATT_PER_DEVICE_VOLUME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-per-device-volume`
- **Environment:** `ASHA_GATT_PER_DEVICE_VOLUME`

### `GATT.MAX_CONCURRENT`

Worker limit for the batch GATT executor; not the global connection semaphore or a promise that every automatic state-change thread uses this pool. Out-of-range values are rejected, not clamped. Session restart.

**Default:**

```json
3
```

**Values / validation:** integer; minimum 1; maximum 32.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.MAX_CONCURRENT` (CLI `--bluetooth-gatt-write-max-concurrent`, ENV `ASHA_BLUETOOTH_GATT_WRITE_MAX_CONCURRENT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-max-concurrent`
- **Environment:** `ASHA_GATT_MAX_CONCURRENT`

### `GATT.BATCH_TIMEOUT`

Seconds to wait for a GATT batch; expiry signals cancellation and cancels pending futures. In-flight remote writes cannot be rolled back. Session restart.

**Default:**

```json
15.0
```

**Values / validation:** number; minimum 0.1; maximum 600.0.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.BATCH_TIMEOUT` (CLI `--bluetooth-gatt-write-batch-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_BATCH_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-batch-timeout`
- **Environment:** `ASHA_GATT_BATCH_TIMEOUT`

### `GATT.BATCH_PER_CALL_TIMEOUT`

Default seconds supplied to individual batch operations; numeric wrapper sampled once per session for the batcher (preflight validates the wrapper domain without sampling). Separate from one-shot script and manual GTK budgets.

**Default:**

```json
"random:2.0,4.0"
```

**Values / validation:** number; minimum 0.1; maximum 60.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.GATT.WRITE.BATCH_PER_CALL_TIMEOUT` (CLI `--bluetooth-gatt-write-batch-per-call-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_BATCH_PER_CALL_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-batch-per-call-timeout`
- **Environment:** `ASHA_GATT_BATCH_PER_CALL_TIMEOUT`

### `GATT.BLUETOOTHCTL_TIMEOUT`

Seconds allowed for the automatic state-change one-shot bluetoothctl script subprocess. Timeout is unconfirmed and does not authorize a repeat. Session restart.

**Default:**

```json
10.0
```

**Values / validation:** number; minimum 0.1; maximum 120.0.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.BLUETOOTHCTL_TIMEOUT` (CLI `--bluetooth-gatt-write-bluetoothctl-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_BLUETOOTHCTL_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-bluetoothctl-timeout`
- **Environment:** `ASHA_GATT_BLUETOOTHCTL_TIMEOUT`

### `GATT.FAIL_MARKERS`

List of output substrings classifying automatic CLI pokes as failed even when bluetoothctl exits 0; entries are lowercased and matched case-insensitively. An explicit empty list removes those text checks and weakens failure detection; blank entries are rejected. Not readback. Session restart.

**Default:**

```json
[
  "failed to write",
  "not connected",
  "unable to connect",
  "failed to connect",
  "connection refused",
  "operation failed"
]
```

**Values / validation:** list of nonblank strings.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.FAIL_MARKERS` (CLI `--bluetooth-gatt-write-fail-markers`, ENV `ASHA_BLUETOOTH_GATT_WRITE_FAIL_MARKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-fail-markers`
- **Environment:** `ASHA_GATT_FAIL_MARKERS`

### `GATT.FAIL_LOG_EXCERPT_CHARS`

Character limit for flattened failed-GATT output excerpts in diagnostics. Rejected (not clamped) outside the range. Session restart.

**Default:**

```json
300
```

**Values / validation:** integer; minimum 20; maximum 10000.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.FAIL_LOG_EXCERPT_CHARS` (CLI `--bluetooth-gatt-write-fail-log-excerpt-chars`, ENV `ASHA_BLUETOOTH_GATT_WRITE_FAIL_LOG_EXCERPT_CHARS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-fail-log-excerpt-chars`
- **Environment:** `ASHA_GATT_FAIL_LOG_EXCERPT_CHARS`

### `GATT.SCRIPT_TEMPLATE`

Captured in frozen BluetoothctlCommandProfile and used by actual
returncode-mode communicate. Exactly three positional %s slots (MAC, UUID, value),
with %% allowed for literal %. Nonblank UTF-8 encodable text without NUL; malformed
formatting fails before pool resources. Session reconstruction required. Templates
remain trusted command configuration, not a sandbox or protocol-correctness guarantee.
When this template equals its canonical default, BTP.EXIT_CMD
supplies the final command (including explicitly identical templates). Any different
custom template remains authoritative. The effective script is cached at construction;
source edits require session reconstruction. Default rendered behavior is unchanged.

stdin script with exactly three %s placeholders filled by MAC, characteristic UUID and value, in that order. Used by automatic one-shot/pool returncode paths. Keep verbs consistent with the CLI; editing BTP verbs does not rewrite a custom template.

**Default:**

```json
"connect %s\ngatt.select-attribute %s\ngatt.write %s\nexit\n"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.SCRIPT_TEMPLATE` (CLI `--bluetooth-transport-bluetoothctl-command-script-template`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_SCRIPT_TEMPLATE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gatt-script-template`
- **Environment:** `ASHA_GATT_SCRIPT_TEMPLATE`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


