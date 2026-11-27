# C++ versus Rust — GUI and Volume Behaviour Comparison

Reference C++: `native/asha_pipewire_sink/` (gtkmm-4 application:
`gui/asha_gui.cxx`, `gui/MainWindow.cxx`, `gui/DeviceWidget.cxx`, with the
backend owned in-process: `asha/Asha.cxx`, the `BluetoothMonitor`, the
`Side` GATT machinery and the PipeWire sink). Rust port:
`asha-rust/crates/asha-gui/src/original/` (model + GTK host),
`asha-rust/crates/asha-app/src/app/gui*.rs` (application wiring).

## Feature-by-feature

| # | Feature | C++ location | Rust location | Behaviour preserved? | Notes |
|---|---|---|---|---|---|
| 1 | Window construction, 2-column grid, 320 width request | `MainWindow.cxx:16-56` | `host_original.rs :: build_window / build_grid` | Yes | Same rows in the same order: title line, Id+HiSync, Reconnect Rssi, left/right device widgets |
| 2 | Window title | *(never set — gtkmm shows the program name)* | `registry.json` `GTK.WINDOW_TITLE` → `gui.rs` → `build_window` | n/a (new) | A port-time invention, mislabelled "ASHA Latency Control"; now `ASHA Manager`, configurable |
| 3 | Title row = device name, "No device found" while searching | `MainWindow.cxx:20` + `:62` (`device.Name()`) | `build_grid` row 0, fed by `feed_model` | Yes (after repair) | Was: hard-coded from a one-shot model; now live |
| 4 | Removal clears the row (distinct from searching) | `MainWindow.cxx:79-84` (`set_label("")`) | `build_grid` + `device_seen` | Yes (after repair) | The port conflated both into "No device found"; now three states, like the C++ |
| 5 | HiSync id line, `0x%016x` | `MainWindow.cxx:92-98` | `build_grid` row 1 | Yes | Same format |
| 6 | Reconnect-RSSI scale: −127..0, value drawn right, round digits 0, default from config | `MainWindow.cxx:33-44` (`Config::RssiPaired()`, default 0) | `build_grid` row 2 | Yes | Value drawing ported (`set_draw_value`, `value_pos(RIGHT)`); default 0 matches `Config.cxx:24`; **display-only in both** — the C++ write was dead code (`MainWindow.cxx:100-103`, empty handler) |
| 7 | Per-side device grid: Name/Battery/Rssi labels | `DeviceWidget.cxx:13-39` | `device_grid` | Yes (after repair) | C++ read `Side::Alias()/Battery()/Rssi()` (live, GATT-notified in the sink); the port now reads live BlueZ telemetry (alias from `DeviceAdded`, RSSI from the monitor's property convergence, battery from `org.bluez.Battery1`). Unavailable values show `—` instead of the C++'s empty strings |
| 8 | Stream-volume scale: −128..0, round digits | `DeviceWidget.cxx:41-51` | `device_grid` | Yes | The C++ did **not** draw the value; the port now does (the task's requirement) |
| 9 | Microphone scale: 0..255 | `DeviceWidget.cxx:53-63` | `device_grid` | Yes | Same, plus the drawn value |
| 10 | Null-device state: volume −128, mic 0, fields blank | `DeviceWidget.cxx:87-93` (`UpdateDevice(nullptr)`) | `device_grid` (the model's `blank()` side) | Yes | The slider floor positions match; labels show the explicit `—` |
| 11 | Volume write path: throttled GATT write | `DeviceWidget.cxx:96-115` → `Side::SetStreamVolume/SetMicrophoneVolume` | `VolumeActions` → `gui.rs :: set_stream_volume / set_microphone_volume` → the manual GATT writer / the manager's write | Yes, plus persistence | The port's confirmed writes additionally feed the volume sync (the `applied` choke point: config persistence + post-connect re-assert) and the per-device registry state — behaviour the C++ never had |
| 12 | `PendingEvent` 500 ms coalescing | `DeviceWidget.cxx:117-147` (`DELAY = 500`) | `host_original.rs :: PendingEvent` (`GTK.ORIGINAL_VOLUME_THROTTLE_MS`, default 500) | Yes | First-of-burst immediate, trailing edge once with the last value; per-control instances like the C++ |
| 13 | Live device updates pushed into the window | `MainWindow.cxx:59-84` (`SetDeviceAdded/Updated/RemovedCallback`) | `refresh` / `refresh_from_feed` + the app's device-event subscriptions | **Yes (after repair)** | This was the port's biggest functional loss: the window was fed once at open. Now every device lifecycle/telemetry event re-feeds it |
| 14 | Battery source | the sink's GATT notifications (`Side::Battery()`) | BlueZ `org.bluez.Battery1` (D-Bus property) | Equivalent data, different transport | Both are the device's real battery percentage; no fabricated values in either |
| 15 | Window close semantics | closing destroyed the `asha::Asha` backend (`MainWindow.hh:36`) | a user close destroys only the window; the backend keeps running; reopen via the single-instance protocol | **Deliberate divergence** (documented in `original.rs`) | The Rust application's lifecycle owner is the process/lock, not the window — reopening a closed window is supported (`gui_reopen_lifecycle` tests) |
| 16 | GUI thread discipline | gtkmm main loop on the main thread | one dedicated `gtk-ui-original` thread owning the `glib::MainLoop` | Equivalent guarantee | All GTK calls on one thread; application threads communicate via `glib::idle_add_once` |
| 17 | Third domain — the physical Output volume | *(does not exist in C++)* | `build_grid` row 4 → `OutputVolumeController` → the PipeWire backend | n/a (new) | Fully documented in `OUTPUT_VOLUME_ARCHITECTURE.md` |
| 18 | Latency block | *(the C++ GUI had no latency controls)* | optional `GTK.SHOW_LATENCY_CONTROLS` block (the Python design's spin buttons) | n/a (new, off by default) | Keeps the default window the pure C++ volume design |

## Regressions found and repaired in this pass

1. **No live model refresh** (C++ feature 13) — restored via the refresh
   path and the device-event subscriptions.
2. **RSSI/battery/volume initial values hard-coded `None`** (C++ features
   7/11) — restored from the live BlueZ telemetry and the coordinator's
   applied-volume state.
3. **The device "Name" showed the MAC** — the C++ showed the alias;
   restored via the registry's alias map.
4. **"No device found" conflation** (C++ feature 4) — restored as three
   states.
5. **The slider values had no numerical display** — the C++ drew values
   only on the reconnect-RSSI scale; the task required numbers on all
   sliders, now drawn on every scale (a deliberate, documented extension
   beyond the C++).

## Functionality the C++ never had (Rust-era additions, preserved)

* The Output volume domain with its `auto`/`hardware`/`software` modes
  and the `hw-both-or-sw-both` policy.
* Volume persistence for the ASHA stream volume (the volume sync) and
  the post-connect re-assert.
* The GUI reopen protocol (a second invocation signals the running
  instance; the single-instance lock), now hardened by the
  `F_DUPFD_CLOEXEC` fix.
* The automation paths (`set_volume`, `set_output_volume`) and the
  widget inspection snapshot used by the tests.
* Headless operation (the GTK feature is optional; the backend runs
  without a display).

## Known remaining differences (documented, deliberate)

* The reconnect-RSSI scale stays display-only — identical to the C++,
  whose write handler was empty (`MainWindow.cxx:100-103`). Its default
  (0) matches `Config.cxx:24`. The sink-side `rssi_paired` setting is not
  mirrored into the app's registry, so the scale is not prefilled from
  it; feeding it would be a new feature, not a repair.
* Battery comes from `org.bluez.Battery1` rather than the sink-internal
  GATT notifications — the same percentage, delivered over D-Bus; a
  device that exposes neither shows `—`.
* The orphaned-sink process leak after a `SIGKILL` (see the bug report,
  §5): pre-existing, correctness-neutral after the lock fix, left
  unchanged because altering the sink child's death semantics is a
  behaviour change beyond this repair's scope.
