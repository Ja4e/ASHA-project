# GUI Repair — Bug Report

Every problem reported against the ASHA Manager GUI, with the root cause,
the exact source location, the fix, and the test that verifies it.

The repository layout below refers to `asha-rust/` inside the delivered
archive (`asha_manager.zip`). Line numbers are from the repaired tree; the
function names are stable identifiers.

---

## 1. Incorrect window title — "ASHA Latency Control"

**Symptom.** The window identified itself as *ASHA Latency Control*, which
describes a 2005-era latency-only tool, not the current manager.

**Root cause.** The title was never code — it was a *configuration default*
carried in the settings registry:

* `asha-rust/crates/asha-config/src/registry.json` — defaults
  `GTK.WINDOW_TITLE = "ASHA Latency Control"` and
  `GTK.GATT_ONLY_TITLE = "ASHA GATT Control"`.
* Resolution chain: `asha-gui/src/settings.rs` (`GuiSettings::resolve`,
  fields `window_title` / `gatt_only_title` / `factory_window_title`, and
  `title_for()` which swaps in the GATT-only title when the latency block is
  hidden and the title is still the factory one) → `asha-app/src/app/gui.rs`
  (`setup`, ~line 357, `resolver.get("GTK.WINDOW_TITLE", ...)` with the
  fallback `"ASHA Devices"`) → `asha-gui/src/original/host_original.rs`
  (`build_window`, `window.set_title(Some(title))`).

**C++ reference.** The C++ `MainWindow.cxx`/`asha_gui.cxx` never set a
window title at all (the gtkmm window shows the program name); every title
in the Rust port was a port-time invention, so renaming it does not
diverge from the C++ behaviour.

**Fix.** Both registry defaults are now `ASHA Manager`
(`registry.json`, `defaults.GTK.WINDOW_TITLE` and
`defaults.GTK.GATT_ONLY_TITLE`, plus the same two entries in
`options[]`), and the defensive fallback in `gui.rs` is `ASHA Manager`.
The title remains fully configurable (`GTK.WINDOW_TITLE`,
`--gtk-window-title`, `ASHA_GTK_WINDOW_TITLE`), so no user override is
affected. Unrelated branding (the desktop app id, the config paths) is
untouched.

**Tests.** `asha-gui/tests/settings_resolver.rs` and
`asha-gui/tests/gtk_window.rs` assert the new defaults end-to-end through
the resolver.

---

## 2. "No device found" shown while a valid device is connected; device fields empty or wrong

**Symptom.** The title row kept showing *No device found*; Name/Id/RSSI/
Battery were empty or showed a MAC instead of a name; nothing updated
after a reconnect.

**Root causes (five, compounding — the window was built once and never
updated).**

1. **No live model refresh existed.** The C++ pushed updates into the
   window (`MainWindow.cxx:59-84` — `SetDeviceAddedCallback /
   SetDeviceUpdatedCallback / SetDeviceRemovedCallback` →
   `UpdateDevice`). The Rust port fed the model exactly once, in
   `OriginalHost::open` (`host_original.rs`), and never again. Every
   later device state change was invisible. *Fixed* by adding
   `OriginalHost::refresh` / `refresh_from_feed`
   (`host_original.rs`) and `WindowHost::refresh_ui`
   (`asha-app/src/app/gui.rs`), driven by real device events —
   subscriptions on `DeviceConnected`, `DeviceDisconnected`,
   `DeviceReconnected` and the new `DeviceTelemetry` topics
   (`gui.rs`, the `gui-model-refresh` worker threads; the callback never
   blocks the dispatch thread).

2. **The feed hard-coded `None`.** `asha-app/src/app/gui_original.rs ::
   feed_model` set `battery: None, rssi: None, stream_volume: None,
   mic_volume: None` for every device. RSSI was already tracked live by
   the BlueZ monitor (`asha-bluetooth/src/monitor.rs ::
   handle_device_property` reacts to `RSSI`, re-enumerates and
   re-emits) but was dropped at the `ManagerEvent::DeviceAdded` boundary
   (`manager.rs`). Battery was not read at all. *Fixed:* the whole chain
   now carries the telemetry — `BluezDevice.battery` +
   `ManagedObjects::battery_of` (`asha-bluetooth/src/bluez.rs`, reading
   `org.bluez.Battery1`/`Percentage`, range-validated 0..100), the
   monitor's wildcard `PropertiesChanged` dispatch now also converges
   Battery1 signals, `ManagerEvent::DeviceAdded` gained `rssi: i16` and
   `battery: Option<u8>`, and `DeviceLifecycleRegistry` stores them
   (`device_lifecycle.rs :: on_manager_event`, the `telemetry` map).
   `feed_model` fills the model from that state.

3. **The device name was the table key.** `feed_model` used
   `snap.identity` as the alias — the lifecycle table is keyed by MAC, so
   the "Name:" row showed a MAC address. The C++ showed the BlueZ
   `Alias`. *Fixed:* `DeviceSnapshot` gained `alias` (fed from
   `ManagerEvent::DeviceAdded.alias`), and the title row uses the device
   name exactly like the C++ `m_pw_name.set_label(device.Name())`, with
   `asha_{hisync}` only as a fallback when BlueZ never reported an alias.

4. **"No device found" could not distinguish searching from removed.**
   The C++ had three states: initial *No device found*, the device name
   while connected, and an **empty** row after removal
   (`MainWindow.cxx:79-84`). The Rust grid mapped *any* empty model to
   "No device found". *Fixed:* `OriginalWindowModel.device_seen` (set by
   the registry's `ever_had_devices()`) + the three-way label logic in
   `host_original.rs :: build_grid`.

5. **Unavailable vs missing was indistinguishable.** Empty battery/RSSI
   fields were unexplained blanks. *Fixed:* both rows now show an
   explicit `—` when the value is unavailable (the device does not
   expose Battery1 / BlueZ has not observed an RSSI) — never a
   fabricated value.

**Reconnect handling.** `ManagerEvent::Reconnected` keeps the lifecycle
entry and the last-known telemetry (the C++ showed the side's last known
values the same way); the GUI refresh subscription re-feeds the window on
the reconnect event, so the fields repopulate. A genuine removal clears
the entry, the identity and the telemetry (`on_manager_event`'s
`DeviceRemoved` arm) — no stale device data survives.

**Tests.**

* `asha-gui/tests/gtk_window_original_refresh.rs` — the full widget-level
  lifecycle on real GTK under Xvfb: searching → connected (alias, `87%`,
  `-58 dB`, slider values) → telemetry updated → unavailable (`—`) →
  removed (empty row, distinct from "No device found") → reconnected.
* `asha-app/src/app/gui_original.rs :: feed_tests` — the feed carries the
  live telemetry, falls back to the coordinator's shared volume, RSSI 0 =
  not observed, removal clears.
* `asha-app/src/app/device_lifecycle.rs :: telemetry_tests` — telemetry
  follows the lifecycle and survives a disconnect; per-device confirmed
  volumes.
* `asha-bluetooth/src/bluez.rs :: battery_tests` — Battery1 percentage
  parsing, refusal of out-of-range values.
* `asha-app/tests/dual_device_lifecycle.rs` — the end-to-end device path
  through the real app + mock BlueZ bus with the new event fields.

---

## 3. Volume sliders start at zero / wrong value

**Symptom.** Sliders displayed 0 (or a stale default) although a valid
initial volume existed.

**Root causes.**

* **Stream/microphone sliders:** `feed_model` supplied `None` for
  `stream_volume`/`mic_volume`, so `device_grid`
  (`host_original.rs`) never called `set_value` and the scales sat at
  their range start (−128 / 0 — the C++ *null-device* state, shown even
  while a device was connected). The application *does* own an honest
  initial value: the coordinator's `last_volume()`
  (`asha-app/src/coordinator.rs`, seeded from `ASHA.SINK_VOLUME` by
  `volume_sync.rs :: attach`, updated by every confirmed GATT write).
  *Fixed:* the feed takes `applied_stream_volume` from the coordinator
  and seeds both sides; a per-device confirmed write
  (`DeviceLifecycleRegistry::set_stream_volume`) takes precedence over
  the shared seed. The initialisation order is now deterministic:
  config → coordinator seed → model feed at `open` → widget
  `set_value` **before** `connect_value_changed` (unchanged — a
  model-driven `set_value` still never triggers a backend write).
* **Output slider:** the model's `output_volume_percent` was
  `unwrap_or(100)`-style only — the feed never consulted the output
  controller. *Fixed:* the feeder closure reads
  `OutputVolumeController::status().percent`
  (`asha-app/src/app/combined_output.rs` — seeded from
  `AUDIO.OUTPUT_VOLUME_DEFAULT` at construction, so it is never an
  uninitialised zero), and the refresh subscriptions keep the slider
  following the controller as applies land (routing start, backend
  restart re-apply).
* **After a drag:** the write threads record the *confirmed* value back
  into the registry (`gui.rs :: set_stream_volume /
  set_microphone_volume` closures) and publish `DeviceTelemetry`, so the
  displayed value converges on what the device actually accepted, not
  merely what was requested (a failed write leaves the old confirmed
  value in the display after the next refresh).

**Tests.** `gtk_window_original_refresh.rs` (the slider initialisation
section), `feed_tests` (shared-seed fallback, per-device precedence).

---

## 4. No numerical value beside the sliders

**Symptom.** The slider positions carried no numbers.

**C++ reference.** The C++ drew values on exactly one scale —
`MainWindow.cxx:40-41`: `m_rssi_reconnect.set_draw_value();
set_value_pos(Gtk::PositionType::RIGHT)` — the Volume/Microphone scales
had `round_digits(0)` but no drawn value.

**Fix.** Every scale in the window now draws its value to the right of
the fill (`host_original.rs :: build_grid` / `device_grid`:
`set_draw_value(true)` + `set_value_pos(RIGHT)` on the Reconnect-RSSI,
stream-volume, microphone and Output scales). The display is pure GTK
state — it updates continuously while dragging, is driven by the same
`value-changed` signal that throttles the backend write, and **adds no
backend writes of its own**. The numbers are domain-true, matching each
scale's range and conversion: ASHA stream volume in its native −128..0
integer, microphone in 0..255, Output in 0..100 percent, reconnect-RSSI
in dB.

**Tests.** `gtk_window_original_refresh.rs` asserts
`stream_draws_value` / `mic_draws_value` / `output_draws_value` on the
live widgets and that the drawn positions equal the model values.

---

## 5. Backend restart after a forced kill left the app locked out ("Another instance is already running")

**Symptom.** Found while verifying the GUI lifecycle: after the
application was `SIGKILL`ed (not gracefully terminated), the next start
was refused with *Another instance is already running* — with no
instance alive. This breaks the documented "forced kill then clean
restart" guarantee and the GUI-reopen protocol.

**Root cause.** The singleton lock is an `flock` on the lock file
(`asha-core/src/lock.rs :: open_and_lock`). The lock descriptor was
duplicated with `libc::dup`, and **`dup(2)` clears `FD_CLOEXEC`** — so
every child process inherited the lock descriptor. The ASHA sink child
(`asha-sink-app`, spawned per streaming session) survived the parent's
`SIGKILL` and kept holding the flock: the kernel still saw a holder, and
the reclaim/dirty-flag logic in `ProcessLockManager` correctly reported
genuine contention. (This is why the second instance died mid-startup
banner: the acquisition check runs between the "Manual GATT (GTK)"
wiring line and the manager construction, and `RunOutcome::LockFailed`
exits the process.)

The bug is pre-existing, but it only becomes *visible* when
`asha-sink-app` is built — in a tree without the sink binary the sink
never spawns, so the lock never leaks. (The delivered tree builds all
binaries, which is how the GUI-reopen test suite exposed it.)

**Fix.** `asha-core/src/lock.rs :: open_and_lock` now duplicates the
descriptor with `fcntl(fd, F_DUPFD_CLOEXEC, 0)` — the atomic
close-on-exec duplicate. Children can no longer inherit the lock; a
`SIGKILL`ed application releases the flock the moment the process dies,
and the next start reclaims the lock file as designed. No locking
semantics changed: the flock, the state file, the dirty-flag release and
the GUI-reopen signalling are untouched.

**Test.** `asha-app/tests/gui_reopen_lifecycle.rs ::
f_forced_kill_then_clean_restart` — previously failed deterministically
in a fully built tree, now passes: the killed instance's lock is
reclaimed, the second instance starts, opens the window, and exits
cleanly.

**Known residue (documented, not silently changed).** The orphaned sink
*processes* themselves still outlive a `SIGKILL`ed parent (they stay
connected to the D-Bus session); they no longer hold the lock, but they
are a process leak. A `PR_SET_PDEATHSIG`-style child-death policy in the
sink spawn would close it; changing child-death semantics of the sink
lifecycle is deliberately *not* done in this repair (constraint 13 —
preserve existing functionality unless a change is technically necessary
and documented; the leak does not break correctness or the restart
guarantee, and the graceful shutdown path already reaps the sink).

---

## 6. GUI updates and blocking

Audited, unchanged, and verified: every GUI mutation still happens on
the single `gtk-ui-original` thread; the refresh path posts the model
build through a `glib::idle_add_once` (`host_original.rs :: post`); the
device-event callbacks spawn short-lived workers and never block the
event dispatch thread (`gui.rs`, the `gui-model-refresh` threads); the
volume writes run on their own threads through the `PendingEvent`
throttle (the C++ `DeviceWidget::PendingEvent` port, 500 ms default,
`GTK.ORIGINAL_VOLUME_THROTTLE_MS`); no PipeWire/D-Bus call is made on
the GTK thread. `OriginalHost::set_volume` / `set_output_volume` /
`snapshot_sliders` use `idle_add_once` from calling threads.
