# GTK Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**69 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

UI and independent manual GATT controls; default GLib context only.

### `GTK.GATT_ROW_MAX_WIDTH`

Maximum manual-GATT row width in logical pixels; preserves the centered, responsive layout.

**Default:**

```json
480
```

**Values / validation:** positive integer; restart required.

- **Canonical name:** `UI.GATT.GATT_ROW_MAX_WIDTH` (CLI `--ui-gatt-gatt-row-max-width`, ENV `ASHA_UI_GATT_GATT_ROW_MAX_WIDTH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-row-max-width`
- **Environment:** `ASHA_GTK_GATT_ROW_MAX_WIDTH`

### `GTK.GATT_ONLY_TITLE`

Alternate title when latency controls are hidden and WINDOW_TITLE still equals the factory title.

**Default:**

```json
"ASHA GATT Control"
```

**Values / validation:** string; restart required.

- **Canonical name:** `UI.GATT.GATT_ONLY_TITLE` (CLI `--ui-gatt-gatt-only-title`, ENV `ASHA_UI_GATT_GATT_ONLY_TITLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-only-title`
- **Environment:** `ASHA_GTK_GATT_ONLY_TITLE`

### `GTK.GATT.ALLOW`

True enables manual GTK GATT requests; False rejects/disables them. Independent from GATT.ALLOW, APP.CLEAN_STATE and audio-combiner enable.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `UI.GATT.ALLOW` (CLI `--ui-gatt-allow`, ENV `ASHA_UI_GATT_ALLOW`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-allow`
- **Environment:** `ASHA_GTK_GATT_ALLOW`

### `GTK.GATT.VOLUME_ID`

Characteristic UUID for manual writes to primary devices; full 128-bit UUID, or a supported four-hex-digit short UUID on native D-Bus. Not inferred from device name. Cache mode prefetches this UUID; restart after edits.

**Default:**

```json
"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"
```

**Values / validation:** string.

- **Canonical name:** `UI.GATT.VOLUME_ID` (CLI `--ui-gatt-volume-id`, ENV `ASHA_UI_GATT_VOLUME_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-volume-id`
- **Environment:** `ASHA_GTK_GATT_VOLUME_ID`

### `GTK.GATT.VOLUME_SEC_ID`

Characteristic UUID for manual secondary writes; independent from automatic GATT.VOLUME_SEC_ID. Cache mode prefetches both manual UUIDs; restart after edits.

**Default:**

```json
"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"
```

**Values / validation:** string.

- **Canonical name:** `UI.GATT.VOLUME_SEC_ID` (CLI `--ui-gatt-volume-sec-id`, ENV `ASHA_UI_GATT_VOLUME_SEC_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-volume-sec-id`
- **Environment:** `ASHA_GTK_GATT_VOLUME_SEC_ID`

### `GTK.GATT.VOLUME_VALUE`

Manual controller fallback hex value for an empty request, e.g. '0xff'. The editable GTK entry initially uses resolved automatic GATT.VOLUME_VALUE instead. Intent/backend confirmation is not physical-volume readback. Must be one hex byte (optional 0x); an invalid value now fails preflight and controller construction instead of the first empty request. Session restart.

**Default:**

```json
"0xff"
```

**Values / validation:** string; one hex byte, e.g. '0xE0'.

- **Canonical name:** `UI.GATT.VOLUME_VALUE` (CLI `--ui-gatt-volume-value`, ENV `ASHA_UI_GATT_VOLUME_VALUE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-volume-value`
- **Environment:** `ASHA_GTK_GATT_VOLUME_VALUE`

The request itself is the signal (2026-10-16): submitting a valid byte through the GATT volume entry records it as the last GUI-requested volume (regardless of the manual write's outcome). The automatic state-change trigger pokes that byte afterwards (see GATT.VOLUME_VALUE) and the next sink launch feeds it converted as --volume (see ASHA.SINK_VOLUME) -- both stay consistent with what was requested here. Invalid entries never update the record; the record is runtime state and is not persisted across application restarts.

### `GTK.GATT.TRIGGER_MODE`

'fixed' waits TRIGGER_DURATION before every manual repetition; 'increment' waits duration * repetition number (1,2,...). Default fixed + 0 seconds sends without a configured pre-write delay. Frozen ManualGattSettings; session restart.

**Default:**

```json
"fixed"
```

**Values / validation:** string; choices 'fixed', 'increment'.

- **Canonical name:** `UI.GATT.TRIGGER_MODE` (CLI `--ui-gatt-trigger-mode`, ENV `ASHA_UI_GATT_TRIGGER_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-trigger-mode`
- **Environment:** `ASHA_GTK_GATT_TRIGGER_MODE`

### `GTK.GATT.TRIGGER_DURATION`

Seconds of configured pre-write delay for each manual repetition, interpreted by TRIGGER_MODE; 0 removes that delay. Not a D-Bus timeout. Must be finite. Session restart.

**Default:**

```json
0.0
```

**Values / validation:** number; minimum 0; maximum 60.

- **Canonical name:** `UI.GATT.TRIGGER_DURATION` (CLI `--ui-gatt-trigger-duration`, ENV `ASHA_UI_GATT_TRIGGER_DURATION`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-trigger-duration`
- **Environment:** `ASHA_GTK_GATT_TRIGGER_DURATION`

### `GTK.GATT.FREQUENCY_INT`

Manual repetitions per selected device, NOT Hz. 1 means one write. Further repetitions stop after an unconfirmed result; this does not authorize retrying a timeout.

**Default:**

```json
1
```

**Values / validation:** integer; minimum 1; maximum 100.

- **Canonical name:** `UI.GATT.FREQUENCY_INT` (CLI `--ui-gatt-frequency-int`, ENV `ASHA_UI_GATT_FREQUENCY_INT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-frequency-int`
- **Environment:** `ASHA_GTK_GATT_FREQUENCY_INT`

### `GTK.GATT.RESOLUTION_STRATEGY`

'fresh_per_write' (default) obtains a fresh managed-object snapshot before EACH GTK write, resolves selected Device1/UUID/ownership, and never consumes the manual connection cache. 'connection_scoped_cache' asynchronously prefetches configured manual UUID paths only after Connected AND ServicesResolved; repeated clicks use a validated cached path without per-click enumeration. Requires BT.USE_DBUS=True and functioning existing D-Bus/GLib notifications; validation rejects bluetoothctl mode. Cache entries have a backend epoch plus monotonic per-device generation; delayed connection-A replies cannot populate connection B. Clear on disconnect/readiness loss, address/ownership changes, relevant GATT additions/removals, Device1 removal, adapter loss, BlueZ owner change, reinitialization/close, or cached-write exception. Qualifying lifecycle events can populate again. Cache miss/not-ready/stale entry sends NO write: no hidden fresh fallback and no click-triggered resolution loop. Either mode submits at most one WriteValue per repetition and never automatically repeats an uncertain write. A remote disconnect after admission remains possible. Restart to change strategy/UUIDs. Automatic ASHA GATT policy and GTK window lifecycle are unaffected.

**Default:**

```json
"fresh_per_write"
```

**Values / validation:** string; choices 'connection_scoped_cache', 'fresh_per_write'.

- **Canonical name:** `UI.GATT.RESOLUTION_STRATEGY` (CLI `--ui-gatt-resolution-strategy`, ENV `ASHA_UI_GATT_RESOLUTION_STRATEGY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-resolution-strategy`
- **Environment:** `ASHA_GTK_GATT_RESOLUTION_STRATEGY`

### `GTK.GATT.WRITE_TIMEOUT`

Seconds for each manual backend write call. A timeout is unconfirmed, not proof nothing reached the device; never automatically resend it.

**Default:**

```json
4.0
```

**Values / validation:** number; minimum 0.1; maximum 60.

- **Canonical name:** `UI.GATT.WRITE_TIMEOUT` (CLI `--ui-gatt-write-timeout`, ENV `ASHA_UI_GATT_WRITE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-write-timeout`
- **Environment:** `ASHA_GTK_GATT_WRITE_TIMEOUT`

### `GTK.GATT.READ_TIMEOUT`

Seconds for the retained manual read API when called programmatically. The GTK volume UI does NOT issue ReadValue/readback or use this as confirmation of physical volume.

**Default:**

```json
4.0
```

**Values / validation:** number; minimum 0.1; maximum 60.

- **Canonical name:** `UI.GATT.READ_TIMEOUT` (CLI `--ui-gatt-read-timeout`, ENV `ASHA_UI_GATT_READ_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-read-timeout`
- **Environment:** `ASHA_GTK_GATT_READ_TIMEOUT`

### `GTK.DESIGN`

Which window design the GUI builds: `original` (the faithful port of the reference C++ PipeWire GUI — the sink-name title, the HiSync `Id:` line, the `Reconnect Rssi` scale, and the fixed left/right device widgets showing each aid's name, battery, RSSI and the horizontal volume/microphone sliders; see `GTK.SHOW_LATENCY_CONTROLS` for appending the latency block) or `legacy` (the previous Rust window, the Python design's port). Both designs share the same services backend and the close/reopen guarantees: closing the window never stops the ASHA backend.

The `original` window's sliders WRITE like the reference C++: a stream-volume change (-128..0) posts the two's-complement byte to that side's ASHA volume characteristic (the `GATT.VOLUME_ID` / `GATT.VOLUME_SEC_ID` UUIDs, chosen by the device's primary/secondary type — the same GattWriter, and the same volume persistence, as the manual GATT queue), and a microphone change (0..255) writes the byte to the external-volume characteristic (`GATT.MIC_VOLUME_ID` / `GATT.MIC_VOLUME_SEC_ID`). Rapid bursts coalesce on the C++ `PendingEvent` discipline (`GTK.ORIGINAL_VOLUME_THROTTLE_MS`). The write targets the device the slider's column displays (the ASHA identity's side bit); a side with no resolved device skips the write and logs. The "Reconnect Rssi" scale stays display-only — the reference C++ shipped its write commented out (`SetRssiPaired` TODO) and this application has no RSSI-threshold consumer either.

**Default:**

```json
"original"
```

**Values / validation:** `original` / `legacy`.

- **Canonical name:** `UI.APPLICATION.DESIGN` (CLI `--ui-application-design`, ENV `ASHA_UI_APPLICATION_DESIGN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-design`
- **Environment:** `ASHA_GTK_DESIGN`
- **Change class:** live (applies when the GUI next opens)

### `GTK.SHOW_LATENCY_CONTROLS`

Whether the ORIGINAL-design window also shows the latency controls: the PYTHON design's block (the `Latency Settings (ms)` heading, the two spin buttons and the Apply/Reset buttons — the same block, settings and semantics the legacy window shows) appended BELOW the device widgets, so volume and latency live in ONE window. Off by default: the original window is the C++ volume design only. The legacy design ignores this switch (it shows the latency controls when the audio combiner runs).

**Default:**

```json
false
```

**Values / validation:** boolean.

- **Canonical name:** `UI.GTK.SHOW_LATENCY_CONTROLS` (CLI `--ui-gtk-show-latency-controls`, ENV `ASHA_UI_GTK_SHOW_LATENCY_CONTROLS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-show-latency-controls`
- **Environment:** `ASHA_GTK_SHOW_LATENCY_CONTROLS`
- **Change class:** session_restart

### `GTK.ORIGINAL_VOLUME_THROTTLE_MS`

The original design's slider-write coalescing window in milliseconds (the reference C++ `DeviceWidget::PendingEvent`): the first value change of a burst writes immediately, later changes coalesce and the LAST value writes once after the window elapses.

**Default:**

```json
500
```

**Values / validation:** integer, 0..5000 ms.

- **Canonical name:** `UI.GTK.ORIGINAL_VOLUME_THROTTLE_MS` (CLI `--ui-gtk-original-volume-throttle-ms`, ENV `ASHA_UI_GTK_ORIGINAL_VOLUME_THROTTLE_MS`)
- **CLI:** `--gtk-original-volume-throttle-ms`
- **Environment:** `ASHA_GTK_ORIGINAL_VOLUME_THROTTLE_MS`
- **Change class:** live

### `GTK.ENABLED`

True enables the GTK control UI when GTK is available; False keeps normal startup headless. With no configured devices a missing default config is generated and startup continues (GUI setup view or headless `[FIRST-RUN]` diagnostics); the historical no-devices exit-3 path was removed. Does not imply audio/Bluetooth success.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `UI.APPLICATION.ENABLED` (CLI `--ui-application-enabled`, ENV `ASHA_UI_APPLICATION_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-enabled`
- **Environment:** `ASHA_GTK_ENABLED`

### `GTK.WIDGET_CREATE_TIMEOUT`

Seconds a worker may wait for GTK widget/window creation acknowledgement; do not confuse with a wire-operation budget.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `UI.GTK.WIDGET_CREATE_TIMEOUT` (CLI `--ui-gtk-widget-create-timeout`, ENV `ASHA_UI_GTK_WIDGET_CREATE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-widget-create-timeout`
- **Environment:** `ASHA_GTK_WIDGET_CREATE_TIMEOUT`

### `GTK.WIDGET_POLL_INTERVAL`

Seconds between checks while waiting for widget creation; UI work remains on the default GLib context.

**Default:**

```json
0.05
```

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX.

- **Canonical name:** `UI.GTK.WIDGET_POLL_INTERVAL` (CLI `--ui-gtk-widget-poll-interval`, ENV `ASHA_UI_GTK_WIDGET_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-widget-poll-interval`
- **Environment:** `ASHA_GTK_WIDGET_POLL_INTERVAL`

### `GTK.RESTART_CLOSE_TIMEOUT`

Seconds allowed for acknowledging GUI closure during restart handling; KEEP_ON_RECONNECT can preserve the window instead.

**Default:**

```json
3.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `UI.GTK.RESTART_CLOSE_TIMEOUT` (CLI `--ui-gtk-restart-close-timeout`, ENV `ASHA_UI_GTK_RESTART_CLOSE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-restart-close-timeout`
- **Environment:** `ASHA_GTK_RESTART_CLOSE_TIMEOUT`

### `GTK.THREAD_JOIN_TIMEOUT`

Seconds allowed for the GUI manager's bounded thread shutdown/join path. Does not move GTK onto a competing GLib context.

**Default:**

```json
3.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `UI.GTK.THREAD_JOIN_TIMEOUT` (CLI `--ui-gtk-thread-join-timeout`, ENV `ASHA_UI_GTK_THREAD_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-thread-join-timeout`
- **Environment:** `ASHA_GTK_THREAD_JOIN_TIMEOUT`

### `GTK.UI_POLL_INTERVAL`

Seconds for the GUI manager's existing service-loop/event checks; not a new Bluetooth polling mechanism.

**Default:**

```json
0.1
```

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX.

- **Canonical name:** `UI.GTK.UI_POLL_INTERVAL` (CLI `--ui-gtk-ui-poll-interval`, ENV `ASHA_UI_GTK_UI_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-ui-poll-interval`
- **Environment:** `ASHA_GTK_UI_POLL_INTERVAL`

### `GTK.KEEP_ON_RECONNECT`

True keeps the window during ASHA restart/reconnect handling; False permits existing restart-driven close behavior. Ordinary DeviceDisconnected is not itself a window-close instruction.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `UI.APPLICATION.KEEP_ON_RECONNECT` (CLI `--ui-application-keep-on-reconnect`, ENV `ASHA_UI_APPLICATION_KEEP_ON_RECONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-keep-on-reconnect`
- **Environment:** `ASHA_GTK_KEEP_ON_RECONNECT`

### `GTK.WINDOW_TITLE`

Human-readable GTK window title; not the desktop application ID or a device-selection string.

**Default:**

```json
"ASHA Latency Control"
```

**Values / validation:** string.

- **Canonical name:** `UI.GTK.WINDOW_TITLE` (CLI `--ui-gtk-window-title`, ENV `ASHA_UI_GTK_WINDOW_TITLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-window-title`
- **Environment:** `ASHA_GTK_WINDOW_TITLE`

### `GTK.WINDOW_WIDTH`

Requested initial window width in logical pixels. Content can require more space; this does not change the centered manual-GATT row's 480-pixel maximum.

**Default:**

```json
-1
```

**Values / validation:** integer -1..2147483647 (2**31-1); -1 opens at the measured natural width. An explicit value is honored as the opening width but clamped to the content's measured minimum (and to `GTK.WINDOW_MIN_WIDTH` in the original design).

- **Canonical name:** `UI.GTK.WINDOW_WIDTH` (CLI `--ui-gtk-window-width`, ENV `ASHA_UI_GTK_WINDOW_WIDTH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-window-width`
- **Environment:** `ASHA_GTK_WINDOW_WIDTH`

### `GTK.WINDOW_HEIGHT`

Requested initial window height in logical pixels; natural widget sizes/layout may require more than this hint.

**Default:**

```json
-1
```

**Values / validation:** integer -1..2147483647 (2**31-1); -1 opens at the measured natural height. An explicit value is honored as the opening height but clamped to the content's measured minimum.

- **Canonical name:** `UI.GTK.WINDOW_HEIGHT` (CLI `--ui-gtk-window-height`, ENV `ASHA_UI_GTK_WINDOW_HEIGHT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-window-height`
- **Environment:** `ASHA_GTK_WINDOW_HEIGHT`

### `GTK.LATENCY_MIN`

Lower GTK latency-control bound in milliseconds; must not exceed LATENCY_MAX. Only relevant when the real combiner's controls are shown.

**Default:**

```json
0
```

**Values / validation:** integer; minimum 0; maximum 500.

- **Canonical name:** `UI.GTK.LATENCY_MIN` (CLI `--ui-gtk-latency-min`, ENV `ASHA_UI_GTK_LATENCY_MIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-latency-min`
- **Environment:** `ASHA_GTK_LATENCY_MIN`

### `GTK.LATENCY_MAX`

Upper GTK latency-control bound in milliseconds; must be at least LATENCY_MIN. Distinct from packet-loss adjustment ceiling.

**Default:**

```json
500
```

**Values / validation:** integer; minimum 0; maximum 500.

- **Canonical name:** `UI.GTK.LATENCY_MAX` (CLI `--ui-gtk-latency-max`, ENV `ASHA_UI_GTK_LATENCY_MAX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-latency-max`
- **Environment:** `ASHA_GTK_LATENCY_MAX`

### `GTK.LATENCY_STEP`

Positive integer millisecond increment for the GTK latency control; zero is invalid.

**Default:**

```json
1
```

**Values / validation:** integer 1..2147483647 (2**31-1).

- **Canonical name:** `UI.GTK.LATENCY_STEP` (CLI `--ui-gtk-latency-step`, ENV `ASHA_UI_GTK_LATENCY_STEP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-latency-step`
- **Environment:** `ASHA_GTK_LATENCY_STEP`

### `GTK.MARGIN`

Outer widget margin in logical pixels; use a nonnegative integer. 0 removes the configured margin.

**Default:**

```json
10
```

**Values / validation:** integer 0..2147483647 (2**31-1).

- **Canonical name:** `UI.GTK.MARGIN` (CLI `--ui-gtk-margin`, ENV `ASHA_UI_GTK_MARGIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-margin`
- **Environment:** `ASHA_GTK_MARGIN`

### `GTK.LAYOUT_SPACING`

Logical-pixel spacing between layout items; 0 permits no extra spacing. Does not change the GATT row's width cap.

**Default:**

```json
10
```

**Values / validation:** integer; minimum 0; maximum 100.

- **Canonical name:** `UI.GTK.LAYOUT_SPACING` (CLI `--ui-gtk-layout-spacing`, ENV `ASHA_UI_GTK_LAYOUT_SPACING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-layout-spacing`
- **Environment:** `ASHA_GTK_LAYOUT_SPACING`

### `GTK.GATT_VOLUME_ENTRY_MAX_LEN`

Maximum characters in the editable manual hex-value entry, including any 0x prefix. This is a text limit, not an allowed physical volume range.

**Default:**

```json
10
```

**Values / validation:** integer; minimum 1; maximum 128.

- **Canonical name:** `UI.GATT.GATT_VOLUME_ENTRY_MAX_LEN` (CLI `--ui-gatt-gatt-volume-entry-max-len`, ENV `ASHA_UI_GATT_GATT_VOLUME_ENTRY_MAX_LEN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-volume-entry-max-len`
- **Environment:** `ASHA_GTK_GATT_VOLUME_ENTRY_MAX_LEN`

### `GTK.WINDOW_READY_POLL_SLICE`

Seconds per event-wait slice while waiting for the window-ready condition; keeps waiting bounded/responsive.

**Default:**

```json
0.1
```

**Values / validation:** number; minimum 0.005; maximum 1.0.

- **Canonical name:** `UI.GTK.WINDOW_READY_POLL_SLICE` (CLI `--ui-gtk-window-ready-poll-slice`, ENV `ASHA_UI_GTK_WINDOW_READY_POLL_SLICE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-window-ready-poll-slice`
- **Environment:** `ASHA_GTK_WINDOW_READY_POLL_SLICE`

### `GTK.RESTART_BUTTON_LABEL`

Label of the button that closes and recreates the GTK window. Display text only.

**Default:**

```json
"Restart GUI"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GTK.RESTART_BUTTON_LABEL` (CLI `--ui-gtk-restart-button-label`, ENV `ASHA_UI_GTK_RESTART_BUTTON_LABEL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-restart-button-label`
- **Environment:** `ASHA_GTK_RESTART_BUTTON_LABEL`

### `GTK.DEVICES_NONE_TEXT`

Device-list text shown while no device is connected. Display text only.

**Default:**

```json
"Devices: none"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GTK.DEVICES_NONE_TEXT` (CLI `--ui-gtk-devices-none-text`, ENV `ASHA_UI_GTK_DEVICES_NONE_TEXT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-devices-none-text`
- **Environment:** `ASHA_GTK_DEVICES_NONE_TEXT`

### `GTK.DEVICES_PREFIX`

Text placed before the comma-separated "name (type)" list of connected devices. Display text only.

**Default:**

```json
"Devices: "
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GTK.DEVICES_PREFIX` (CLI `--ui-gtk-devices-prefix`, ENV `ASHA_UI_GTK_DEVICES_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-devices-prefix`
- **Environment:** `ASHA_GTK_DEVICES_PREFIX`

### `GTK.APPLY_BUTTON_LABEL`

Label of the button that applies the two latency values (latency controls only). Display text only.

**Default:**

```json
"Apply"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GTK.APPLY_BUTTON_LABEL` (CLI `--ui-gtk-apply-button-label`, ENV `ASHA_UI_GTK_APPLY_BUTTON_LABEL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-apply-button-label`
- **Environment:** `ASHA_GTK_APPLY_BUTTON_LABEL`

### `GTK.RESET_BUTTON_LABEL`

Label of the button that restores the resolved startup latencies (latency controls only). Display text only.

**Default:**

```json
"Reset to startup"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GTK.RESET_BUTTON_LABEL` (CLI `--ui-gtk-reset-button-label`, ENV `ASHA_UI_GTK_RESET_BUTTON_LABEL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-reset-button-label`
- **Environment:** `ASHA_GTK_RESET_BUTTON_LABEL`

### `GTK.RESET_BUTTON_TOOLTIP`

Tooltip of the reset button; the button restores the resolved startup configuration either way. Display text only.

**Default:**

```json
"Restore resolved startup configuration (ENV/CLI/file), not factory defaults"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GTK.RESET_BUTTON_TOOLTIP` (CLI `--ui-gtk-reset-button-tooltip`, ENV `ASHA_UI_GTK_RESET_BUTTON_TOOLTIP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-reset-button-tooltip`
- **Environment:** `ASHA_GTK_RESET_BUTTON_TOOLTIP`

### `GTK.LATENCY_HEADING`

Heading above the two latency spin buttons (latency controls only); the values stay milliseconds. Display text only.

**Default:**

```json
"Latency Settings (ms)"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GTK.LATENCY_HEADING` (CLI `--ui-gtk-latency-heading`, ENV `ASHA_UI_GTK_LATENCY_HEADING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-latency-heading`
- **Environment:** `ASHA_GTK_LATENCY_HEADING`

### `GTK.GATT_VOLUME_HEADING`

Heading above the manual GATT volume entry; the entry still accepts one hex byte. Display text only.

**Default:**

```json
"GATT Volume (hex)"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_VOLUME_HEADING` (CLI `--ui-gatt-gatt-volume-heading`, ENV `ASHA_UI_GATT_GATT_VOLUME_HEADING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-volume-heading`
- **Environment:** `ASHA_GTK_GATT_VOLUME_HEADING`

### `GTK.GATT_TRIGGER_LABEL`

Label of the button that sends the manual GATT volume write. Display text only.

**Default:**

```json
"Trigger GATT"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_TRIGGER_LABEL` (CLI `--ui-gatt-gatt-trigger-label`, ENV `ASHA_UI_GATT_GATT_TRIGGER_LABEL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-trigger-label`
- **Environment:** `ASHA_GTK_GATT_TRIGGER_LABEL`

### `GTK.GATT_INVALID_PLACEHOLDER`

Placeholder of the volume entry when the configured automatic volume is not one hex byte. Display text only.

**Default:**

```json
"Invalid configured volume"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_INVALID_PLACEHOLDER` (CLI `--ui-gatt-gatt-invalid-placeholder`, ENV `ASHA_UI_GATT_GATT_INVALID_PLACEHOLDER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-invalid-placeholder`
- **Environment:** `ASHA_GTK_GATT_INVALID_PLACEHOLDER`

### `GTK.GATT_VOLUME_TOOLTIP`

Tooltip of the volume entry while it shows the configured automatic value. Display text only.

**Default:**

```json
"Configured automatic ASHA volume (GATT.VOLUME_VALUE); not write confirmation"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_VOLUME_TOOLTIP` (CLI `--ui-gatt-gatt-volume-tooltip`, ENV `ASHA_UI_GATT_GATT_VOLUME_TOOLTIP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-volume-tooltip`
- **Environment:** `ASHA_GTK_GATT_VOLUME_TOOLTIP`

### `GTK.GATT_MIXED_PLACEHOLDER`

Placeholder of the volume entry when connected devices last applied different values. Display text only.

**Default:**

```json
"Different device values"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_MIXED_PLACEHOLDER` (CLI `--ui-gatt-gatt-mixed-placeholder`, ENV `ASHA_UI_GATT_GATT_MIXED_PLACEHOLDER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-mixed-placeholder`
- **Environment:** `ASHA_GTK_GATT_MIXED_PLACEHOLDER`

### `GTK.GATT_UNREADABLE_PLACEHOLDER`

Placeholder of the volume entry when a last-applied value cannot be shown. Display text only.

**Default:**

```json
"Read unavailable"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_UNREADABLE_PLACEHOLDER` (CLI `--ui-gatt-gatt-unreadable-placeholder`, ENV `ASHA_UI_GATT_GATT_UNREADABLE_PLACEHOLDER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-unreadable-placeholder`
- **Environment:** `ASHA_GTK_GATT_UNREADABLE_PLACEHOLDER`

### `GTK.GATT_APPLIED_TOOLTIP_HEADER`

First tooltip line above the per-device last-applied values; it does not change what is reported. Display text only.

**Default:**

```json
"Last applied (backend-confirmed, not readback):"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_APPLIED_TOOLTIP_HEADER` (CLI `--ui-gatt-gatt-applied-tooltip-header`, ENV `ASHA_UI_GATT_GATT_APPLIED_TOOLTIP_HEADER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-applied-tooltip-header`
- **Environment:** `ASHA_GTK_GATT_APPLIED_TOOLTIP_HEADER`

### `GTK.GATT_READY_TEXT`

Status line shown while manual GATT writes can be triggered (Bluetooth started, manual GATT allowed, at least one device connected). Display text only; readiness is decided by the controller, not by this text.

**Default:**

```json
"Ready: manual GATT can be triggered"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_READY_TEXT` (CLI `--ui-gatt-gatt-ready-text`, ENV `ASHA_UI_GATT_GATT_READY_TEXT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-ready-text`
- **Environment:** `ASHA_GTK_GATT_READY_TEXT`

### `GTK.GATT_BUSY_TEXT`

Readiness line while Bluetooth startup, restart or shutdown blocks manual GATT writes. Display text only.

**Default:**

```json
"Not ready: Bluetooth startup/restart/shutdown in progress"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_BUSY_TEXT` (CLI `--ui-gatt-gatt-busy-text`, ENV `ASHA_UI_GATT_GATT_BUSY_TEXT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-busy-text`
- **Environment:** `ASHA_GTK_GATT_BUSY_TEXT`

### `GTK.GATT_SETTINGS_ERROR_PREFIX`

Readiness prefix when the manual GATT settings are invalid; shown as '<prefix>: <validation error>'. Display text only.

**Default:**

```json
"Not ready"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_SETTINGS_ERROR_PREFIX` (CLI `--ui-gatt-gatt-settings-error-prefix`, ENV `ASHA_UI_GATT_GATT_SETTINGS_ERROR_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-settings-error-prefix`
- **Environment:** `ASHA_GTK_GATT_SETTINGS_ERROR_PREFIX`

### `GTK.GATT_DISABLED_TEXT`

Readiness line when GTK.GATT.ALLOW is false. Display text only.

**Default:**

```json
"Not ready: manual GATT is disabled"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_DISABLED_TEXT` (CLI `--ui-gatt-gatt-disabled-text`, ENV `ASHA_UI_GATT_GATT_DISABLED_TEXT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-disabled-text`
- **Environment:** `ASHA_GTK_GATT_DISABLED_TEXT`

### `GTK.GATT_NO_DEVICES_TEXT`

Readiness line when no device is connected. Display text only.

**Default:**

```json
"Not ready: no connected devices"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_NO_DEVICES_TEXT` (CLI `--ui-gatt-gatt-no-devices-text`, ENV `ASHA_UI_GATT_GATT_NO_DEVICES_TEXT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-no-devices-text`
- **Environment:** `ASHA_GTK_GATT_NO_DEVICES_TEXT`

### `GTK.GATT_UNAVAILABLE_TEXT`

Readiness line when the window has no manual GATT controller. Display text only.

**Default:**

```json
"Not ready: manual GATT controller unavailable"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_UNAVAILABLE_TEXT` (CLI `--ui-gatt-gatt-unavailable-text`, ENV `ASHA_UI_GATT_GATT_UNAVAILABLE_TEXT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-unavailable-text`
- **Environment:** `ASHA_GTK_GATT_UNAVAILABLE_TEXT`

### `GTK.GATT_ENTRY_INVALID_TEXT`

Readiness line when the controller is ready but the volume entry does not hold one hex byte. Display text only.

**Default:**

```json
"Not ready: enter one hex byte"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_ENTRY_INVALID_TEXT` (CLI `--ui-gatt-gatt-entry-invalid-text`, ENV `ASHA_UI_GATT_GATT_ENTRY_INVALID_TEXT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-entry-invalid-text`
- **Environment:** `ASHA_GTK_GATT_ENTRY_INVALID_TEXT`

### `GTK.GATT_EMPTY_ENTRY_STATUS`

Status after the trigger button is pressed with an empty volume entry; nothing is queued. Display text only.

**Default:**

```json
"Enter a hex volume value"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_EMPTY_ENTRY_STATUS` (CLI `--ui-gatt-gatt-empty-entry-status`, ENV `ASHA_UI_GATT_GATT_EMPTY_ENTRY_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-empty-entry-status`
- **Environment:** `ASHA_GTK_GATT_EMPTY_ENTRY_STATUS`

### `GTK.GATT_INVALID_ENTRY_STATUS`

Status after the trigger button is pressed with an entry that is not one hex byte; nothing is queued. Display text only.

**Default:**

```json
"Enter one hex byte, e.g. 0xE0"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_INVALID_ENTRY_STATUS` (CLI `--ui-gatt-gatt-invalid-entry-status`, ENV `ASHA_UI_GATT_GATT_INVALID_ENTRY_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-invalid-entry-status`
- **Environment:** `ASHA_GTK_GATT_INVALID_ENTRY_STATUS`

### `GTK.GATT_QUEUED_TEMPLATE`

Status after a request is queued. {volume} is replaced by the entered value; write {{ and }} for literal braces. Display text only.

**Default:**

```json
"Queued: {volume}"
```

**Values / validation:** NUL-free UTF-8 text whose only str.format fields are {volume}; session restart required.

- **Canonical name:** `UI.GATT.GATT_QUEUED_TEMPLATE` (CLI `--ui-gatt-gatt-queued-template`, ENV `ASHA_UI_GATT_GATT_QUEUED_TEMPLATE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-queued-template`
- **Environment:** `ASHA_GTK_GATT_QUEUED_TEMPLATE`

### `GTK.GATT_INVALID_VOLUME_STATUS`

Request status when the controller rejects a volume that is not one hex byte. Display text only; the one-byte check itself is fixed.

**Default:**

```json
"Volume must be one hex byte, e.g. 0xE0"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_INVALID_VOLUME_STATUS` (CLI `--ui-gatt-gatt-invalid-volume-status`, ENV `ASHA_UI_GATT_GATT_INVALID_VOLUME_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-invalid-volume-status`
- **Environment:** `ASHA_GTK_GATT_INVALID_VOLUME_STATUS`

### `GTK.GATT_DISABLED_STATUS`

Request status when GTK.GATT.ALLOW is false; nothing is written. Display text only.

**Default:**

```json
"GTK GATT is disabled"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_DISABLED_STATUS` (CLI `--ui-gatt-gatt-disabled-status`, ENV `ASHA_UI_GATT_GATT_DISABLED_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-disabled-status`
- **Environment:** `ASHA_GTK_GATT_DISABLED_STATUS`

### `GTK.GATT_NO_DEVICES_STATUS`

Request status when no device is connected; nothing is written. Display text only.

**Default:**

```json
"No connected devices"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_NO_DEVICES_STATUS` (CLI `--ui-gatt-gatt-no-devices-status`, ENV `ASHA_UI_GATT_GATT_NO_DEVICES_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-no-devices-status`
- **Environment:** `ASHA_GTK_GATT_NO_DEVICES_STATUS`

### `GTK.GATT_BUSY_STATUS`

Request status when Bluetooth startup, restart or shutdown refuses the request; nothing is written. Display text only.

**Default:**

```json
"Bluetooth startup/restart/shutdown in progress"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_BUSY_STATUS` (CLI `--ui-gatt-gatt-busy-status`, ENV `ASHA_UI_GATT_GATT_BUSY_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-busy-status`
- **Environment:** `ASHA_GTK_GATT_BUSY_STATUS`

### `GTK.GATT_SUPERSEDED_STATUS`

Request status when a newer request cancels unsent repetitions; writes already sent are not undone. Display text only.

**Default:**

```json
"Unsent GTK GATT writes canceled"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_SUPERSEDED_STATUS` (CLI `--ui-gatt-gatt-superseded-status`, ENV `ASHA_UI_GATT_GATT_SUPERSEDED_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-superseded-status`
- **Environment:** `ASHA_GTK_GATT_SUPERSEDED_STATUS`

### `GTK.GATT_DISCONNECTED_STATUS`

Failure detail when a device disconnects before its write; shown as '<prefix>: <this text>: <address>'. Display text only.

**Default:**

```json
"Device disconnected before GTK GATT write"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_DISCONNECTED_STATUS` (CLI `--ui-gatt-gatt-disconnected-status`, ENV `ASHA_UI_GATT_GATT_DISCONNECTED_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-disconnected-status`
- **Environment:** `ASHA_GTK_GATT_DISCONNECTED_STATUS`

### `GTK.GATT_UNCONFIRMED_STOP_STATUS`

Failure detail when the backend does not confirm a write; the remaining repetitions are stopped and never retried. Display text only.

**Default:**

```json
"Write not confirmed; remaining repetitions stopped"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_UNCONFIRMED_STOP_STATUS` (CLI `--ui-gatt-gatt-unconfirmed-stop-status`, ENV `ASHA_UI_GATT_GATT_UNCONFIRMED_STOP_STATUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-unconfirmed-stop-status`
- **Environment:** `ASHA_GTK_GATT_UNCONFIRMED_STOP_STATUS`

### `GTK.GATT_COMPLETED_TEMPLATE`

Request status after every write was confirmed. {volume} is the written value and {written} the number of confirmed writes; {{ and }} give literal braces. Display text only.

**Default:**

```json
"Completed: {volume} ({written} write(s))"
```

**Values / validation:** NUL-free UTF-8 text whose only str.format fields are {volume} and {written}; session restart required.

- **Canonical name:** `UI.GATT.GATT_COMPLETED_TEMPLATE` (CLI `--ui-gatt-gatt-completed-template`, ENV `ASHA_UI_GATT_GATT_COMPLETED_TEMPLATE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-completed-template`
- **Environment:** `ASHA_GTK_GATT_COMPLETED_TEMPLATE`

### `GTK.GATT_BOOKKEEPING_ERROR_PREFIX`

Failure prefix when the backend confirmed the write but local bookkeeping failed; shown as '<prefix>: <error>'. Display text only; the outcome classification is fixed.

**Default:**

```json
"Backend confirmed; bookkeeping error"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_BOOKKEEPING_ERROR_PREFIX` (CLI `--ui-gatt-gatt-bookkeeping-error-prefix`, ENV `ASHA_UI_GATT_GATT_BOOKKEEPING_ERROR_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-bookkeeping-error-prefix`
- **Environment:** `ASHA_GTK_GATT_BOOKKEEPING_ERROR_PREFIX`

### `GTK.GATT_NOT_ATTEMPTED_PREFIX`

Failure prefix when the failing write was never sent; shown as '<prefix>: <error>'. Display text only.

**Default:**

```json
"Not attempted"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_NOT_ATTEMPTED_PREFIX` (CLI `--ui-gatt-gatt-not-attempted-prefix`, ENV `ASHA_UI_GATT_GATT_NOT_ATTEMPTED_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-not-attempted-prefix`
- **Environment:** `ASHA_GTK_GATT_NOT_ATTEMPTED_PREFIX`

### `GTK.GATT_UNCONFIRMED_PREFIX`

Failure prefix when a write was sent but not confirmed; shown as '<prefix>: <error>'. Display text only.

**Default:**

```json
"Write not confirmed"
```

**Values / validation:** NUL-free UTF-8 text (may be empty); session restart required.

- **Canonical name:** `UI.GATT.GATT_UNCONFIRMED_PREFIX` (CLI `--ui-gatt-gatt-unconfirmed-prefix`, ENV `ASHA_UI_GATT_GATT_UNCONFIRMED_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-gatt-unconfirmed-prefix`
- **Environment:** `ASHA_GTK_GATT_UNCONFIRMED_PREFIX`

### `GTK.WINDOW_MIN_WIDTH`

Minimum window width floor in logical pixels for the original design; applies to both natural (`-1`) and explicit opening widths.

**Default:**

```json
360
```

**Values / validation:** integer 200..4096. live changes apply without restart.

- **Canonical name:** `UI.GTK.WINDOW_MIN_WIDTH` (CLI `--ui-gtk-window-min-width`, ENV `ASHA_UI_GTK_WINDOW_MIN_WIDTH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-window-min-width`
- **Environment:** `ASHA_GTK_WINDOW_MIN_WIDTH`

### `GTK.SHOW_MICROPHONE`

Master switch for the microphone row; the per-device GATT support signal still gates visibility.

**Default:**

```json
true
```

**Values / validation:** True / False. live changes apply without restart.

- **Canonical name:** `UI.GTK.SHOW_MICROPHONE` (CLI `--ui-gtk-show-microphone`, ENV `ASHA_UI_GTK_SHOW_MICROPHONE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-show-microphone`
- **Environment:** `ASHA_GTK_SHOW_MICROPHONE`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


