# ASHA Manager 0.0.1 — first release

Date: 2026-12-18. Base: the ASHA-project-main tree with the v2 GUI
(r6: natural window sizing, gated combiner body, tools row, device Id
rows, mic-row GATT gating, event-driven streaming RSSI).

This release adds three things on top: the application icon, the
packaging set, and the logging cleanup.

## 1. The application icon (Alt-Tab + window)

`assets/icons/hicolor/` carries the hearing-accessibility logo at the
15 standard sizes (16..512 PNG) plus `scalable/asha-manager.svg`.
The GUI applies it by NAME (`gtk4::Window::set_default_icon_name`
with the `asha-manager` icon), so:

* installed packages (deb/rpm/AppImage/Flatpak/snap) resolve it from
  the system icon theme — every desktop shows it in the window
  decoration, the Alt-Tab/overview, and the taskbar;
* a bare binary tree resolves it through the bundled fallback search
  paths the GUI prepends (`<exe>/../../assets/icons`,
  `<exe>/../share/icons`, `<exe>/../icons`);
* the icon name is threaded through `OriginalHostConfig.icon_name`
  (default from the new `asha_gui::icon::ICON_NAME`), so downstream
  repacks can rebrand by name.

## 2. Packaging (version 0.0.1)

`packaging/` — one source tree, five formats, all shipping the same
two binaries (`asha-manager`, `asha-sink-app`), the icon set, the
desktop launcher (`StartupWMClass=asha-manager`) and the metainfo:

| Format | Layout | Build command |
| --- | --- | --- |
| deb | `deb/DEBIAN/{control,postinst,postrm}` | `packaging/build-deb.sh` (dpkg-deb only) |
| rpm | `rpm/asha-manager.spec` | `rpmbuild -bb packaging/rpm/asha-manager.spec` |
| AppImage | `appimage/` + `build-appdir.sh` | `packaging/appimage/build-appimage.sh` (linuxdeploy) |
| Flatpak | `flatpak/io.github.ja4e.asha-manager.json` (GNOME 47 runtime, org.bluez talk) | `flatpak-builder` |
| snap | `snap/snapcraft.yaml` (core24, bluez/audio plugs) | `snapcraft --use-lxd` |

`packaging/build-all.sh` builds everything the local toolchain can
produce and prints the exact command for the rest. The deb was
actually built and verified in this environment
(`dist/asha-manager_0.0.1_amd64.deb`, dpkg-deb listing checked:
binaries + 15 PNG sizes + SVG + desktop + metainfo + maintainer
scripts).

## 3. Logging cleanup (logging-only)

Problem: startup printed 34 `[WIRING]` implementation lines at INFO,
the sink's output was re-tagged twice on mirror
(`[INFO] [SINK-OUTPUT] [INFO] [BT-STARTUP] …`), several components
double-printed their own tag (`[COORD] [COORD] …`, `[ASHA-CONTROL]
[ASHA-CONTROL] …`, `[OUTPUT-VOLUME] [OUTPUT-VOLUME] …`), the
`[SINK-OUTPUT]` mirror flooded the per-second ring statistics line
at INFO, the mgmt-observer "unavailable" line printed twice on every
plain-session start, and eight log literals carried stray runs of
embedded spaces.

Changes (all level/format only — no behavior, timing, or data path
was touched):

* **True duplicate prefixes stripped (82 sites, verified by logger
  tag)**: COORD (9), ASHA-CONTROL (32), OUTPUT-VOLUME (27), VOL-BRIDGE
  (8), REMOVAL (3), COMBINER (2), CONNECT-COOLDOWN (1). Each of these
  components' loggers already prefix the tag, so the embedded copy in
  the message printed it twice.
* **NOT stripped (kept intentionally)**: the embedded prefixes in
  messages printed under a DIFFERENT logger's tag — `[GUI]`, `[HEALTH]`,
  `[RECONN]`, `[TIMELINE]`, `[SINK-LIFECYCLE]`, `[DEVICE]`,
  `[FIRST-RUN]`, `[SINK]` — they are the channel marker in lines like
  `[ASHA] [GUI] GTK4 window opened` (several tests pin them).
* **[WIRING] block**: the 13-line parity table moved to DEBUG;
  operational identity stays at INFO — `[WIRING] Application runtime`,
  `[WIRING] Bluetooth transport: RUST manager`, the audio-backend
  flavour, `[WIRING] Signal watcher: signalfd`,
  `[WIRING] Manual pairing workflow: ENABLED`,
  `[FIRST-RUN] Config checked:` (test needles, all verified present).
* **[SINK-OUTPUT] mirror** (`sink.rs`): the sink's own
  `[ERROR]/[WARNING]/[INFO]/[DEBUG]` tag is stripped (one level column
  per line — was `[INFO] [SINK-OUTPUT] [INFO] [BT-*]`), blank lines
  are dropped, and the per-second `Ring Occupancy:` heartbeat goes to
  DEBUG (the ring parser consumes it before mirroring; new tests pin
  `is_ring_stats_line` + the level mapping).
* **[OBS] mgmt observer**: the failed start is cached on the hub
  (`observer_failed`), so the second call site stays silent, and the
  line dropped to DEBUG (expected on any plain user session).
* **Shared-crate startup noise** (manager and sink print the same
  sequence — two PROCESSES doing the same BlueZ setup; the mirror made
  it look quadruple): `Initializing Bluetooth manager`, the
  agent-registration trio, GATT-profile registration, `Device
  discovered`, `Device classified ASHA (5/5…)`, adapter
  `generation changed`, `tracked adapter path changed`, adapter power
  state probes, discovery-init/request → DEBUG. Kept at INFO: `D-Bus
  connection established`, the adapter POWER transition,
  `ASHA device ready`, `BlueZ service available`, discovery OWNED
  result, and every real event (connected/disconnected/removed,
  ADV-MONITOR events, advertising state).
* **Space-run literals fixed** (8): `manager.rs` (6), `lifecycle.rs`
  (1: `signalfd … shutdown event`), `pw/commands.rs` (1), plus
  `gatt.rs`, `diagnose/collect.rs`, `process_lifecycle.rs`,
  `original_window.rs`, `panic_containment.rs` — the CLI help
  alignment columns and sink usage strings are intentional and
  untouched.
* Two clippy regressions from the cleanup fixed (`format!("{line}")`
  → `&line`, `parts.next().as_deref()` → `parts.next()`).

## 4. Translations (gettext PO structure, GUI + logs)

The 0.0.1 follow-up: every user-visible string is translatable through
ordinary gettext catalogs — the same PO files translators already
know — with zero new runtime dependencies (the release binaries stay
self-contained for AppImage/snap).

* **`asha-i18n` (new crate)**: a dependency-free PO parser (the
  xgettext subset: continuations, escapes, plurals, lenient recovery
  from a half-saved file), a MO writer/reader (the hashless layout
  msgfmt itself accepts), locale resolution
  (`ASHA_LANGUAGE` > `LANGUAGE` > `LC_ALL`/`LC_MESSAGES`/`LANG`),
  and the `tr!()` macro with English fallback. 12 unit tests pin the
  formats end-to-end, including a compile→read-back round-trip of a
  real catalog.
* **GUI**: all 41 user-visible literals (buttons, labels, headings,
  the first-run setup flow, the tools row) resolve through `tr!()`;
  the catalog installs once at GUI startup. Untranslated entries fall
  back to English, so a half-finished catalog never breaks the UI.
* **Logs**: the single funnel (`logging::log_with`) looks every line
  up by its exact literal — one translation point for the whole
  workspace. Static lines translate; DYNAMIC lines (with device
  names, MACs, counts, paths) intentionally stay English: the
  `asha-manager-logs.pot` extraction excludes them, and
  `po/README.md` documents the policy.
* **Catalogs**: `po/asha-manager-gui.pot` (41 msgids),
  `po/asha-manager-logs.pot` (134 static msgids) — regenerated by
  the dependency-free `tools/gen_pot.py`; `tools/compile_po.py`
  builds the installable `.mo` tree; `po/LINGUAS` lists the
  languages; `po/README.md` is the translator's guide; `po/de.po`
  ships as the verified example (40 entries, complete GUI).
* **Configuration**: `APP.LANGUAGE` (canonical `I18N.LANGUAGE`,
  env `ASHA_APP_LANGUAGE`, flags `--app-language`/
  `--i18n-language`) — registered through the normal config
  registry (schema/defaults/canonical/status/pinned), and the
  registry verifier's stale invariants (734/727 counts, wrong since
  the hardware-profile round) were corrected to the true values —
  it now fully PASSES again.
* **Packaging**: all five formats install the compiled catalogs at
  `<prefix>/share/locale/<lang>/LC_MESSAGES/asha-manager.mo`; the
  AppImage exports `ASHA_LOCALE_DIR` from its AppRun.
* **Documentation**: README's new Translations section;
  `CONFIGURATION.md` documents `APP.LANGUAGE`; `CLI_REFERENCE.md`
  gains the `--i18n-language` example; `packaging/README.md`
  explains the per-format locale layout.

## 5. Verification (0.0.1 + i18n)

* `cargo fmt --all -- --check` — clean.
* `cargo clippy --workspace --all-targets` — 0 warnings.
* `cargo check --workspace --all-targets` — 0 errors.
* Registry verifier (`extract_registry.py --verify`) — 10/10 PASS
  (its counts were stale on the pre-i18n baseline too; they now
  derive from the real registry).
* Full `cargo test --workspace --no-fail-fast` — **1529 passed, 0
  failed** across 106 suites (the 1517-test baseline + the 12
  asha-i18n tests; `evidence/test_full.log`). The registry's own
  integrity suite (13 tests) pins the one-leaf-per-option invariant
  the new key had to satisfy. The 13
  process-level test needles were each verified present in the
  source, and every previously affected suite was re-run after each
  fix. The sink-mirror cleanup has its own unit tests
  (`is_ring_stats_line`, the level mapping, blank-line drop).
* Runtime evidence: `evidence/` (the cleaned startup log and the
  icon window captures) and `evidence-i18n/` (the app running with
  the German catalog: `Lock released` logs as `Sperre freigegeben`,
  dynamic lines stay English, the translated window capture, and a
  `tr!()`-level check against the packaged `.mo`).

## Earlier

The application was ported from Python to Rust (manager, Bluetooth,

# ASHA Manager — v2 GUI implementation (2026-12-18, r6)

Source base: ASHA-project-main.zip (2026-12-17). All changes are in
`asha-rust/`. Everything is configurable; the v2 design is the default.

## 1. Window sizing — natural −1×−1 everywhere

`crates/asha-gui/src/original/host_original/widgets.rs` `build_window`: both
hardcoded sizes are gone.

- Startup/setup window: was `set_default_size(560, 760)`.
- Management window: was `set_default_size(320, 330 + rows*34)`.

Both now use `set_default_size(-1, -1)` (GTK derives the default from the
VISIBLE widgets — a hidden combiner body shrinks the window, a full section
grows it, and the bottom blank strip at launch is structurally gone) plus
`set_size_request(GTK.WINDOW_MIN_WIDTH, -1)` as the only floor
(`GTK.WINDOW_WIDTH/HEIGHT` still override, as before).

## 2. Combiner visibility — the disabled state shows no dead controls

Previously only 5 widgets were gated on `model.combiner_enabled`. The v2
rules gate the whole combiner-only body — all of it flipping IN PLACE on a
live toggle (folded into `CombinerLive::latency_widgets` via the new
`COMBINER_GATED_ROWS` list — no rebuild, sliders stay draggable):

- "Save output devices" row
- both per-side rows (target dropdown — the "(None)" control — the
  LEFT/RIGHT/BOTH channel pack, the latency spin)
- the "Devices: …" list label

The heading + Enabled toggle STAY visible (the user must be able to
re-enable). Verified by `gtk_combiner_visibility.rs` via the new
`SliderSnapshot.combiner_body_visible` field, asserted at both flips.

## 3. Startup window — two button rows

`build_setup_page`: row 1 = Start Discovery / Stop Discovery / [spacer] /
Retry Discovery (right edge); row 2 = Open setup (left) / [spacer] /
Diagnostics (right). Natural-width buttons keep the window compact.

## 4. Management window — tools always reachable + device IDs

- New row above the process controls: **[Retry Discovery] [Open Setup]
  [Diagnostics]** — usable mid-session, including while streaming, so a
  problem report can be attached while it is live. Kill All Processes /
  Restart / Quit ASHA Manager are retained untouched below it.
- Each device grid gained an "Id:" row: the MAC BlueZ reports plus the
  ASHA HiSync id in hex once the ReadOnlyProperties read verified it
  ("AA:BB:CC:DD:EE:F1 · HiSync 0x…") — whatever identity the device
  provided; hidden while nothing is known; updated in place.

## 5. Microphone row — shown only when the device supports it

- Support signal: the BlueCaster external-volume GATT characteristic
  (`f3f594f9-e210-48f3-85e2-4b0cf235a9d3`), observed at DeviceReady on the
  manager worker thread (`ASHA_EXTERNAL_VOLUME_UUID`, new const beside
  `ASHA_REQUIRED_UUIDS` in `asha-bluetooth/src/bluez.rs`).
- `DeviceTelemetry.mic_supported` (new) → `DeviceSnapshot` →
  `OriginalDeviceModel` → the row renders only when
  `mic_supported && show_microphone`. `GTK.SHOW_MICROPHONE` (new key,
  default **true**) is the config kill-switch. An unsupported aid hides the
  row entirely (was: always shown, a dead slider).
- mock_bluez: `add_asha MAC ALIAS mic` attaches the characteristic, so both
  branches are demonstrable.

## 6. RSSI while streaming — EVENT-DRIVEN (no polling)

The user's directive: do not poll — use events. Two event sources, zero
timers:

1. **Discovery/property events** (already wired): BlueZ
   `PropertiesChanged` → monitor absorb → `DeviceAdded` →
   `DeviceTelemetry` publish → GUI in-place Rssi label refresh.
2. **Streaming events** (the new path): the sink's per-second stats line
   carries the optional tail `Rssi: <l>, <r>` — what the DEVICES reported
   this second while streaming.
   - `crates/asha-app/src/ring.rs`: `parse_ring_line` now captures groups
     9/10 into `Stats.rssi_l/rssi_r` (`crates/asha-audio`'s `Stats` grew
     the two `Option<i16>` fields; absent tail = `None`).
   - `crates/asha-app/src/app/event_handlers.rs` `handle_sink_line`: on a
     line with a tail, the observations route into the per-device
     telemetry through the registry's resolved ASHA identities
     (`Side::Left` → `rssi_l`, `Side::Right` → `rssi_r`;
     `observe_stream_rssi`), then `DeviceTelemetry` is published per
     device — the GUI's existing subscription refreshes the Rssi labels
     in place.
   - Honesty rule: the sink prints `0, 0` when no side reported; `0` is
     stored as `None` ("not observed"), never rendered as a fake 0 dB.
   - `set_prop MAC RSSI <v>` on mock_bluez exercises the
     `PropertiesChanged` path; the stats tail exercises the streaming
     path (see the evidence run).

## 7. New configuration keys

| Key | Default | Meaning |
| --- | --- | --- |
| `GTK.WINDOW_MIN_WIDTH` | 360 | minimum width floor under natural −1×−1 |
| `GTK.SHOW_MICROPHONE` | true | microphone row master switch (the per-device GATT support signal still gates) |

Registered like the existing GTK knobs (canonical `UI.GTK.*` aliases, live
change class, CLI `--gtk-window-min-width` / `--gtk-show-microphone`, ENV
`ASHA_GTK_*`, schemas; `int_strict_keys` grew to 59 — the
`registry_integrity` pinned count was updated with it).

## 8. Files touched (asha-rust)

- asha-gui: original.rs, original/host_original.rs, widgets.rs, window.rs
  (+ all test call sites of `OriginalHostConfig` / `OriginalDeviceModel` /
  `DeviceWidgetState`)
- asha-app: ring.rs, app/event_handlers.rs, app/device_lifecycle.rs,
  app/gui_original.rs, app/gui/original_window.rs
- asha-audio: packet_loss.rs (`Stats` +2 fields)
- asha-bluetooth: bluez.rs (`ASHA_EXTERNAL_VOLUME_UUID`)
- asha-mock-bluez: bin/mock_bluez.rs (`add_asha … mic`)
- asha-config: registry.json (2 keys), tests/registry_integrity.rs (count)

## 9. Verification

- `cargo check --workspace --all-targets` — clean, first pass.
- Full `cargo test --workspace --no-fail-fast` under Xvfb
  (`ASHA_REQUIRE_DISPLAY=1`): summary in `evidence/test_full.log`.
- New unit tests: the Rssi-tail capture (ring.rs), the per-device
  streaming-RSSI routing incl. the 0-marker rule (device_lifecycle.rs),
  the gated-body visibility assertions (gtk_combiner_visibility.rs).
- Runtime captures (Xvfb + mock_bluez): startup window, management window
  combiner-off, combiner-on, and a streaming-RSSI change — PNGs under
  `evidence/`.

## 10. Retained features (nothing removed)

Start/Stop/Retry Discovery (setup page and now the management window),
volume sliders, Reconnect Rssi threshold slider, latency block,
Kill All Processes / Restart / Quit, first-run setup flow, diagnostics,
HiSync Id row, target dropdowns when the combiner is on. The legacy Rust
window is unchanged (it already used natural sizing).

## [Unreleased] — 2026-12-18: release qualification fixes

- **CI portability fix (`pidfd_tests` / subprocess tests):** the timeout
  tests no longer execute a symlinked `sleep` from a temporary directory
  (CI temp mounts can be `noexec` and BusyBox-style `sleep` dispatches on
  `argv[0]`). Each direct-child probe now uses the real `sleep` binary
  with a unique fractional duration and finds the exact process through
  `/proc/<pid>/cmdline`; module/process-unique probes prevent parallel
  collisions (the coverage run exposed the collision case).
- **Live pipeline tests fixed and enabled:** `pw_live_pipeline` was
  ignored on PipeWire 1.6.12/WirePlumber 0.5.21 because its `TeeBuffer`
  test double hard-coded `is_device_streaming() == true` and inherited
  the default `silence_flow_ok() == true`. The initial PipeWire PAUSED
  at stream connect engages the pause-hold policy, and the next
  PAUSED→STREAMING edge therefore wrongly concluded the device never
  stopped, skipping the ACP Start. `TeeBuffer` now delegates both
  queries to the real aggregator buffer; both pipeline tests pass and
  are no longer ignored.
- **Live native-routing tests enabled:** `pw_live_routes`
  (`native_dual_output_end_to_end`,
  `native_per_target_branch_gains_end_to_end`) and `pw_live_registry`
  now run in the live-PipeWire verification surface; the registry test
  honors `ASHA_REQUIRE_LIVE_PW=1` instead of skipping when required.
- **Release archive gate hardened:** `make_release_archive.sh` now
  excludes root-level as well as nested `.git`, `target`, `core`,
  `__pycache__`, `.pytest_cache` and coverage-profile artifacts (the
  previous `*/.git/*` pattern still packed the root `.git/` tree into
  the archive). `check_archive_clean.py` rejects `.git`/`.pytest_cache`
  metadata and `*.profraw`/`*.profdata`; CI's release-archive job added
  a VCS-negative control. `.gitignore` ignores coverage profiles.
- **CI live-graph runtime:** the integration job now installs the
  `pipewire` / `wireplumber` daemon binaries alongside the development
  libraries, so the required-mode sink panic-containment and process
  tests can actually start their isolated live PipeWire graph instead
  of failing on a missing binary.
- **Documentation:** verification status updated to reflect the
  2026-12-18 partial single-aid hardware validation and the current
  automated-suite counts; remaining hardware gates remain explicitly
  unverified where evidence does not exist.

## [Unreleased] — 2026-12-13: CI verification fixes (on the r17 tree)

- `registry_integrity` pinned counts updated to the r17 registry, each re-derived from
  `registry.json` itself before editing: `options_count_is_pinned` 721 → **734**
  (options + schema), `defaults_tree_is_37_sections_and_707_leaves` →
  **`..._720_leaves`** (37 sections unchanged, 714 → **727** leaves — the thirteen r17
  keys each carry a default), `canonical_maps_715_registered_names_onto_685_targets` →
  **`canonical_maps_734_registered_names_onto_727_targets`** (721 → **734** names,
  714 → **727** distinct canonical targets). The unit-side pin in `registry.rs` was
  already 734; the three integration pins were the stale ones and would have failed the
  unit + workspace test jobs.
- Flaky `sink::tests::ensure_running_reuses_the_live_session` hardened (it failed once
  per tree across full CI runs, never solo, always under load). Root cause: the test's
  LIVE-session premise rested on a bare `cat` surviving an arbitrary scheduler window —
  the reuse fast-path is sound, but on a loaded runner the child can die before the
  assertions, flipping `ensure_running` into its documented respawn branch (pid
  mismatch) or failing the trailing liveness check. Fix: freeze the child with SIGSTOP
  right after spawn (fds stay open — no EOF, no death latch; the session is LIVE by
  construction, not by timing), strengthen the reuse assertion to `Arc::ptr_eq`
  (same session object, not merely same pid), and SIGCONT before teardown so the reap
  chain runs exactly like the other lifecycle tests. The test's subject — a live session
  is reused, not replaced — is now fully exercised with zero dependence on wall-clock
  luck. Verified: 200 solo runs + 10 full-binary runs under 4-core full load, 0 failures.

## [Unreleased] — 2026-12-11 (r17): every bounded wait configurable, with an unbounded (event-only) sentinel

The r15/r16 event-driven waits introduced their windows and budgets as CONSTANTS
("No new setting: the windows and budgets are constants"). r17 makes every one
of them a registered setting, each with the r16 value as the default (bit-for-bit
identical behavior out of the box), and gives every wait an UNBOUNDED sentinel:
`0` (or any negative number) means no deadline and no polling — the wait is
purely event-driven (one condvar wake per relevant signal), still ended by
shutdown/cancel at once. The missed-signal safety slices are settings too, so
"unbounded + no safety slice" is the true zero-poll mode the request named.

### The four r16 bounds (now settings)
- `APP.CONNECT_ADAPTER_WAIT_BUDGET_S` (120.0): the initial connect's free-wait budget for a not-ready adapter. `0` = wait as long as the adapter takes.
- `APP.CONNECT_IN_PROGRESS_FREE_RETRIES` (3): free retries for an in-flight Connect on the initial connect. `0` = unbounded.
- `RECONN.ADAPTER_OFF_BUDGET_S` (600.0): the reconnect worker's free adapter-off budget. `0` = unbounded.
- `RECONN.IN_PROGRESS_FREE_RETRIES` (3): the worker's free in-flight retries. `0` = unbounded.
- The refusal back-off shape is configurable as well: `APP.CONNECT_REFUSED_BACKOFF_MULTIPLIER` (1.5; 0/1 = flat) and `APP.CONNECT_REFUSED_BACKOFF_CAP_X` (4.0; 0 = no cap).

### The other waits (top-to-bottom sweep of the audit's hard-coded list)
- `BTP.SERVICES_RESOLVED_TIMEOUT` (15.0, previously a registered-but-unwired key): the ServicesResolved deadline in gatt.rs. `0` = no deadline (the 0.2 s missed-signal slice still bounds one wait unless `BTP.SERVICES_RESOLVED_POLL_INTERVAL` is also lowered).
- `BTP.CONNECT_FAILURE_RECHECK_S` (2.0) / `BTP.CONNECT_IN_PROGRESS_RECHECK_S` (6.0): the monitor's failed-reply re-check windows. `0` = take the reply at face value.
- `RECONN.WAIT_SAFETY_SLICE_S` (30.0) and `DBUS.WAIT_SAFETY_SLICE_S` (1.0): the missed-signal safety slices of the adapter waits (worker / initial-connect+monitor). `0` = pure event-driven: no slice, no polling — every wake comes from the adapter latch (`timeout_s <= 0` then waits on the latch with `Duration::MAX`).
- `BT.RPA_FRESHNESS_S` (300; the asha-sink binary reads it as its `rpa_freshness_s` option): how long an object-path RPA stays the preferred connect candidate. `0` = never stale.
- `AUDIO.PULSE_BACKOFF_CAP_S` (8.0): the pactl subscribe respawn backoff cap. `0` = unbounded doubling (stop still slices it).
- `AUDIO.PIPEWIRE_CALL_TIMEOUT_S` (30.0): the native backend's per-call answer deadline. `0` = wait indefinitely (shutdown tears the channel down).

### Defaults are the r16 constants
- Every new key's registered default equals the old hard-coded value, verified by the new equivalence tests (`default_policy_equals_the_r16_constants`, `default_backoff_equals_the_r16_constants`, `the_default_policy_reproduces_the_r16_waits`, `the_r16_default_freshness_keeps_the_historical_order`) plus the existing 253-test asha-bluetooth lib suite, 19 asha-side tests (now also compiled under `--features side`), both integration files, and the asha-config registry suite (options count 721 → 734).
- NOT validated on hardware. All keys are `session_restart` pinned: they are read once per wiring/dispatch and take effect on the next connect/reconnect session.

## [Unreleased] — 2026-12-08: connect robustness — typed failures, a re-check against the real link state, and waits chosen by the reason

### A failed Connect is re-checked against the real link (asha-bluetooth `Monitor::connect_device_classified`)
- BlueZ regularly answers `Device1.Connect` with a timeout / `br-connection-canceled` / abort while the link comes up moments later. The error used to stand immediately, so a connection that was in fact up fed the connect-failure cooldown, the device-removal policy and the controller's off/on recovery counter. A failure is now re-checked against the device's authoritative `Connected` property (immediately, then every 150 ms): 2 s for an ordinary failure, 6 s for `InProgress`; if the link is up the call succeeds. A vanished object and an adapter that is not ready are not re-checked (nothing to read / no link can exist).
- CORRECTION to the first version of this change: the in-progress detection compared the RENDERED failure text (`call_failure_error_parts` returns the whole rendering as the "name" and an empty message), so the 6 s window never applied to a real BlueZ error and the earlier test only passed because the 2 s window happened to cover its delay. The classification now comes from the typed D-Bus error (name and description separately); `a_connect_in_progress_waits_for_the_earlier_attempt` raises the link at 3 s (past the ordinary window) and fails when the long window is disabled (mutation-checked).
- Diagnostics for the open question "why does BlueZ report these false failures": the success warning now names the classified kind, the reported text and HOW MANY MS AFTER THE ERROR REPLY the link was observed up. The CAUSE is NOT diagnosed here — the repository holds no hardware log of it; those warnings are the evidence to collect.

### Typed connect failures (`asha_bluetooth::connect_failure`)
- `ConnectFailureKind` (Vanished / InProgress / NotReady / AbortedLocally / Timeout / Refused), `BluetoothManager::connect_device_classified` (one shared implementation with `connect_device`: the same gating and one-shot terminal classification), `retry_wait` (the wait that follows each kind) and `ConnectRetryPlanner` (the initial connect's bounded retry policy as pure state).

### Initial connect (`App::connect`)
- The wait before a retry now depends on the reason: an adapter that is not ready is waited for (event-driven, read-only — the adapter is never switched on) without spending a retry, bounded to 120 s; an earlier Connect still in flight gets a short wait without spending a retry, at most 3 times; a host-aborted attempt retries sooner; repeated refusals back off (×1.5, capped at ×4) instead of one fixed delay. Shutdown ends every wait at once.
- The `manager` mutex is no longer held across the blocking `pair_device` / `connect_device` calls (the guard lived for the whole expression and stalled the GUI, Kill/Restart and shutdown for up to the connect timeout).

### Reconnect worker (`reconnect.rs`)
- `ReconnectTransport::try_connect_outcome` / `wait_adapter_powered` (defaults keep every existing transport working). A `NotReady` answer is waited out (event-driven, bounded by `ADAPTER_OFF_BUDGET_S` = 600 s) and never counted — previously an adapter that was merely off consumed the attempt budget and pushed the device toward dormant; an in-flight Connect is retried for free (≤ 3). In-attempt retries use the per-kind wait.
- Tests: 19 in `connect_failure` / `connect_kind_tests` (classification, planner, worker), 3 new bus tests; the adapter-wait arm, the long window and the re-check were each mutation-checked.
- NOT validated on hardware. No new setting: the windows and budgets are constants.

## 2026-11-29 (5) — the Output slider removed; Kill All Processes / Restart buttons in the original window

- **The "Output:" slider is gone** (the original window's Row 4, the combined-output percent scale): it had no observable effect on the audio path, and the real volume controls — the per-device GATT stream (−128..0) and microphone (0..255) sliders — remain. Removed end-to-end: the widget row and its `OUTPUT_SLIDERS` tracking, the `SliderSnapshot` output fields, `OriginalWindowModel::{output_volume_percent, output_read_only, output_muted}`, `VolumeActions::set_output_volume`, the app's `gtk-output-volume` worker wiring, and the `output_volume_percent` argument of `feed_model`. The physical output level stays where it always was: the desktop's own volume control.
- **"Kill All Processes" / "Restart" buttons** close the original window (a separator + button pair below the latency block): Kill All stops the managed ASHA sink session — the graceful `ASHA.SHUTDOWN_SIGNAL` (SIGINT) → grace → SIGTERM → SIGKILL chain with the full reader reap — and KEEPS it down: the new `ProcessControl` suspension flag holds the supervisor's recovery respawn off (without it the main loop's poll would undo the kill within one 0.5 s tick). Restart clears the suspension and spawns a fresh session (any live one is replaced first) — it works from any state: suspended, live, or dead. The application itself (manager + GUI) stays up in both cases; the actions run off the GUI thread (the kill chain's graceful phase can wait seconds).
- **`asha-app`'s `gui` feature re-scoped**: `asha-gui` is now a non-optional dependency with `default-features = false` (model only, no GTK system libraries) and `gui = ["asha-gui/gtk"]`; `gui_original` (the model feed — pure logic over the lifecycle registry) is ungated, so its tests run HEADLESS. The widget layer (`app/gui.rs`, `asha-gui/host*`) stays behind the feature.
- **Verified headless**: asha-app **298 passed** (was 287: +5 `process_control` tests, the `gui_original` feed tests now running headless, the feed signature change), asha-gui **31**, asha-sink **91**, asha-audio **75**; the same two sandbox-environmental failures as the pristine build (the combiner-exit timing race; the sink-death test that needs the real pipewire-built `asha-sink-app` — libpipewire headers are unavailable on this host). `cargo fmt --check` clean; `cargo clippy -p asha-gui -p asha-app --no-default-features --all-targets -- -D warnings` clean.
- **The gtk widget layer's verification** (it compiles only with the `gtk` feature — GTK4 dev libraries are unavailable on this build host, so no gtk compile ran here): every gtk-gated file was DIFF-AUDITED against the pristine git tree (2dc5822) hunk by hunk — every difference is an intended removal (the Output slider) or addition (SessionActions, the button row); a static cross-check confirms every thread-local used via `.with()` is declared; a call-site arity check confirms `build_window` (7 args), `build_grid` (6), `update_window_in_place` (1) and every touched struct literal (`VolumeActions` = the two GATT channels, `SessionActions` = kill_all+restart, `OriginalHostConfig` carries `session`) match the new signatures. This audit was added AFTER a first delivery shipped with a script-cut bug (11 widget statics accidentally removed with `OUTPUT_SLIDERS` — 62 compile errors); the restoration is verbatim from git history. Run `cargo test -p asha-gui` on a machine with GTK4 dev libraries (under Xvfb for the window tests) for the full window-level verification.

## 2026-11-29 (4) — ASHA.SILENCE_HOLD_SECONDS=0 actually works again (the silence-hold window restored for every algorithm)

- **The established semantics** (the configurability matrix's `ASHA.SILENCE_HOLD_SECONDS` row, `SilencePolicy`'s doc, and the `PHASE80C_silence_hold_zero_fix` code): `> 0` — on a PipeWire PAUSED the sides are NOT stopped for up to that many seconds (the registry default 30 s; a resume inside the window needs NO ACP Stop/Start; expiry without a resume runs the normal stop); `forever` — no expiry; **`0.0 && !forever` — the legacy immediate stop on every pause**. Zero is a configured value, never "unset".
- **The regression**: pw.rs's PAUSED arm had grown an algorithm-conditional early branch — for the `threaded` buffer variants (the DEFAULT) a PAUSED did NOTHING: no hold engagement, no immediate stop. Both the zero semantics AND the window's expiry were unreachable for the default algorithm (the manager's deferred stop was the only thing that could ever stop the stream, and only when its dispatch was enabled). The PHASE80C code engaged the hold — or stopped immediately — for EVERY algorithm.
- **The fix**: the PAUSED arm decides through `pause_hold_engages(policy)` (`hold_seconds > 0 || forever`) — algorithm-independent; the hold ticker itself decides whether to FEED silence packets (`ticker_feeds_silence`, the `threaded*` variants pace their own dry-ring silence and get a timing-only ticker — no direct sends, the existing contract). The pause-hold machinery moved OUT of the `pipewire`-gated module into `asha-sink/src/pause_hold.rs` (pure `Buffer`-boundary logic): the policy is now compiled — and its tests run — WITHOUT libpipewire, which is exactly why the regression was invisible before (pw.rs only compiled with the feature on).
- **The zero trace (all layers verified)**: the resolver passes a configured `0.0` (only an ABSENT key falls back to the registry's 30.0 — new test); `sink.rs` ALWAYS forwards `--silence_hold` including 0 (the sink's own default is 30 s — omitting the token silently kept the 30 s hold; already fixed, covered by `silence_hold_zero_from_config_reaches_the_sink_argv`); the sink's argv parse bounds are 0..86400 with 0 valid; the manager's clamp `max(ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS, SILENCE_HOLD)` (INFINITY under `forever`) keeps the manager's stop behind the sink's hold decision, and a 0/0 configuration dispatches the stop IMMEDIATELY.
- **Tests (new)**: `paused_policy_decision_table_covers_thirty_and_zero` (30/0/forever × threaded/ticker, the decision the PAUSED arm takes); `a_repeated_pause_supersedes_the_previous_hold_exactly_once` (a superseded ticker exits without stopping — no stale timers, one stop); the nine hold tests now run headless in `pause_hold`; `zero_silence_hold_with_a_zero_min_pause_stops_immediately`, `repeated_pause_reports_coalesce_into_one_stop`, `shutdown_cancels_a_pending_deferred_stop` (the manager's deferred-stop lifecycle), and `a_configured_zero_silence_hold_is_not_masked_by_the_default` (the resolver). The live pipeline test's threaded policy corrected to the 30 s window it always meant (its reconnect-continuity contract requires a hold; `0.0` is the immediate stop that would defeat it).
- **Reverted**: the previous entry's `cleanup_loopback` null-sink 0% write — it was a misreading of "stop stream silence with 0" (a routing-side volume operation, not the silence-hold semantics) and is unrelated to this fix.
- **Verified**: asha-sink **91 passed** (including the 9 pause-hold tests, now headless) + asha-audio **75 passed** + asha-app headless **287 passed**, with the same two sandbox-environmental failures as the pristine prior build (the combiner-exit timing race and the sink-death test that needs the real pipewire-built `asha-sink-app`); `cargo fmt --check` clean; `cargo clippy -p asha-sink -p asha-app --no-default-features --all-targets -- -D warnings` clean. The pw.rs PAUSED-arm edit itself compiles only with the `pipewire` feature (libpipewire headers are unavailable on this build host — review-verified; the moved `pause_hold` module carries the logic and its tests).

## 2026-11-29 (3) — the legacy backend grows the branch surface; stop-side silence; latency/channel/volume fixes

- **The pactl backend implements the per-branch operations** (this is what every "not supported by this backend" warning was): `PactlBackend` now carries a SHARED `LegacyBranchTable` (every instance the session factory constructs sees the same branches — the combiner's creations, the barrier's gates and the volume controller's gain meet in one place) plus the topology's channel maps. **The routing gate**: hold/release mute/unmute every branch's null sink (`set-sink-mute`, the branch's OWN source — never the loopback targets, the user's devices); the observed state parses the full `pactl list sinks` (present = the null exists, gated = the observed mute flag). **The software gain**: one linear amplitude → the pulse CUBIC percent → every branch's null sink (`0.6` linear ≈ `84%` pulse); an empty branch set is a no-op, never a refusal (a refusal would drive the caller's sink-volume fallback onto the combined sink on every slider move). **The live channel selection**: the branch's loopback is recreated with the new `channel_map` (unload + load — the same shape a latency change takes). `observe_sink`/`set_sink_mute`/`set_sink_volume_linear`/`probe_output_volume` are also implemented (pactl never *claims* the hardware marker — Auto mode falls to the now-working branch gain honestly). Five new unit tests + the process-level channel seeding test cover the surface.
- **Latency adjust fixed to the Python contract**: the GUI's Apply gated on the BOOTSTRAP `combiner_enabled` constant — a session whose combiner was enabled later (the toggle) or whose startup constant disagreed silently refused every pair ("latency does not work"). The pair now ALWAYS reaches `Combiner::set_latencies` (a running combiner recreates the loopbacks at the new `latency_msec`; a stopped one records the desired values), and an out-of-range refusal is LOUD (the allowed range is logged — the Python raises through `check_latency`).
- **Volume in software mode no longer makes sound**: the gain lands on the branch null sinks (in-branch, pre-loopback — a plain sink-volume write; no combine-module rebalance), and the inactive "hardware stage at maximum" write happens ONLY when the observed level is not already the maximum — an unconditional pactl write on every slider move was rebalancing the combine module (the audible artifact). The Python original's rule holds: a physical device's volume is never written by this application.
- **`routing-target-1` explained and removed from the device rows**: it is a lifecycle pseudo-device (`routing-target-N`, one per routing side, recorded from the combiner's dual report for the logs/diagnostics) — NOT an audio-streamer device. The original window's model feed now filters the `routing-target-` prefix: the ASHA streamer's left/right rows show hearing aids only (the combiner and the streamer stay separate surfaces).
- **Logging hygiene**: the `[DUAL-BARRIER] [DUAL-BARRIER]` doubled prefix (the logger's tag + a manual prefix in the message) and the same `[OUTPUT-VOLUME]` doubling are gone; the `routing branch gates unavailable` warning class no longer fires on the legacy backend at all (the gates exist there now).
- **Verified**: the headless suites **340 passed / 0 failed** (asha-audio incl. the 5 new branch tests, asha-app unit + integration), the remaining crates **424 passed / 0 failed**; `cargo fmt --check` clean; `cargo clippy -p asha-audio -p asha-app --no-default-features --all-targets -- -D warnings` clean. This build host lacks the GTK4/PipeWire dev headers (no root), so the gui-feature compile (incl. the `gui.rs` latency edit — mechanical: one gate expression removed, one field dropped) and the 42 Xvfb GTK tests were NOT runnable here; the two process-level failures on this host (the combiner-exit timing race and the sink-death test that needs the real `asha-sink-app`) reproduce IDENTICALLY on the pristine prior build in this sandbox — environmental, not regressions.

## 2026-11-29 (2) — the volume policy, the main-audio routing, the exit cleanup and the device dropdowns

- **Why 159%?** The output-volume controller (software mode is the default) wrote its percent straight onto the loopback TARGETS — the user's physical output devices (`set-sink-volume bluez_output.… 159%`). Fixed: the volume surface is the application's OWN combined sink (the in-process branch gain on the native backend), and a physical device's volume is never written by this application anymore — the legacy device-volume save/restore in the combiner is gone with it.
- **The loopback volume policy (as requested)**: each side's null sink — the loopback's source — is created at **0%** (silent while the topology is still sorting) and opens to **100%** exactly when the side is routed; the last side's attach is the "all sorted" moment. Verified in the pactl wire sequence.
- **The main audio routes through the combiner**: a completed start moves the session's DEFAULT SINK to the combined sink (`AUDIO.COMBINER_TAKE_DEFAULT`, default on), remembering the prior default first. Stop, the dual stop and the process exit RESTORE it — the session never points at an unloaded sink after the app goes away (this is what made the exit look "not removed properly": the modules did unload, but the default was left dangling at the dead combined sink). A server restart invalidates the remembered prior; the next start re-observes it.
- **The exit cleanup is now visible and proven**: the shutdown path restores the default and unloads every owned module BEFORE the backend teardown, logs "Audio combiner stopped (shutdown)…", and the new process test (`combiner_exit_cleanup`) asserts the whole contract end-to-end through the logging pactl shim: take while running, 0%→100% loopback source, zero device-volume writes, restore + unload at SIGTERM.
- **The GUI reshape**: the section is titled **"Audio Combiner"** (was "Latency Settings (ms)") — it IS the enable/disable for the combiner; the "Share audio across devices" toggle and the "Devices" count spinner are REMOVED (they echoed the startup configuration, so the GUI kept overriding the user's setting); each side's fixed device label is replaced by an **output-device DROPDOWN** over the live sink list — a pick retargets that side's loopback LIVE through one monitor reconcile; a **Save output devices** button persists the picks to the config file (`AUDIO.ROUTING.TARGET1/2` as exact-name selectors) unconditionally, whatever the persistence settings say, with the result shown beside it.
- **The zombie loopback question (recap)**: yes — foreign `module-loopback`/`module-null-sink`/`module-combine-sink` entries referencing the topology names are reaped every `AUDIO.ZOMBIE_RECONCILE_INTERVAL` (30 s) and on audio-server events; a clean exit unloads everything the app owns.
- **Verified**: full workspace **837 passed / 0 failed**; the GTK suite under Xvfb **42 passed / 0 failed** (new: the dropdown in-place test); `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings` clean; the registry (709 options), example-config and documentation checks green.

## 2026-11-29 — the combiner's Enabled toggle actually works; latency settings hide when disabled

- **The bug**: the GUI's Enabled toggle was anchored to `AUDIO.COMBINER_ENABLED` — with the default (false) every check snapped back on the next model refresh, so the button did nothing; and even with the config enabled, "off" only held the forwarding gates while the loopback/null/combine modules kept routing, and `engine_release` (which waits for branch readiness) ran ON the GTK thread.
- **The fix**: the toggle now drives a RUNTIME enabled state (`combiner_runtime`, seeded from the configuration at bootstrap). **Off**: the acknowledged HOLD runs immediately, the topology stops through the ESTABLISHED stop lifecycle on a worker (`stop_combiner_for_disable` — the modules unload, the active count observes the drop), and the model refresh follows at once. **On**: the established start lifecycle runs on a worker (targets, the configured sharing count, the branches, the channel seeding) and the release — with its readiness/generation checks — FOLLOWS the start, never precedes it, never on the GTK thread. The feed reports the runtime state, so the toggle can never snap back to the startup configuration; a runtime-disabled combiner is no longer resurrected by a reconnect or an audio-server restart.
- **The latency settings + status hide when disabled**: the spins, the Apply/Reset row, the automatic-latency toggle and the two status lines belong to a RUNNING combiner (it needs those latency settings) — they flip visibility IN PLACE when the combiner is disabled (no rebuild: the rebuild counter in the snapshot proves it), and the channel packs / sharing controls / devices row stay reachable so the user re-enables without a restart.
- **Zombie loopback reconciliation (verified, already present, now runtime-gated)**: `Combiner::reconcile_foreign_modules` reaps FOREIGN `module-loopback` / `module-null-sink` / `module-combine-sink` entries whose arguments reference our topology names — every `AUDIO.ZOMBIE_RECONCILE_INTERVAL` (default 30 s), on audio-server events, and after restarts — while owned module ids and unrelated modules are left alone (the `zombie_reconcile_unloads_only_foreign_topology_modules` test covers the loopback case). A clean exit unloads everything the app owns (`stop` + `begin_shutdown`); modules leaked by a KILLED manager are exactly what the interval pass reaps. The pass now follows the RUNTIME state (a GUI-disabled combiner still reaps while it runs; the gate is no longer only the startup configuration).
- **Verified**: full workspace **831 passed / 0 failed**; the GTK suite under Xvfb **41 passed / 0 failed** (new: `disabled_combiner_hides_the_latency_settings_and_the_status_in_place` — visibility flip, no rebuild, no spurious writes); `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings` clean; docs checks green.

## 2026-11-28 (2) — truthful sharing topology + persistent channel selection

- **The sharing count is now CONFIGURED vs ACTIVE.** `AUDIO.SHARING_COUNT` (validated 1..=2; larger requests rejected explicitly, never truncated) is the configured intent: the GUI spinner records it immediately, the ACTIVE count is OBSERVED from the combiner's established loopback branches (`Combiner::active_shared_outputs`) after every start, monitor pass and stop — never derived from the configuration or the spinner. The new `SharingTopologyState` (`asha-app/src/app/sharing_topology.rs`) carries configured/active/pending/error; a change arms the topology the NEXT combiner start materializes, through the established recovery lifecycle — no branch is torn down from a GTK callback, no second coordinator, the HOLD/RELEASE barrier and readiness/generation checks untouched (a failed activation keeps the gates where the protocol left them — regression-tested).
- **The count of 1 materializes a real single-output topology**: side 1's branch only (no side-2 null or loopback, the combined sink's slaves list is side 1 alone); the monitor never recreates side 2 under it. Verified with the scripted backend and at the process level through a logging `pactl` shim.
- **The GUI shows the truth**: the combiner section gained an in-place status line — `Active sharing count: N` / `Configured sharing count: M`, a `Restart/recovery required to apply` marker whenever they differ (derived from the displayed values), and the activation error. Ordinary status updates swap label text only — never a grid rebuild (a rebuild counter in the snapshot proves it in the tests).
- **Channel selections persist** (`AUDIO.CHAN1`/`CHAN2`, values both/left/right, schema unchanged): a GUI change applies LIVE through the routing backend first, then — only on acceptance — `save_channels_to_config` persists BOTH keys in ONE atomic write to the canonical `AUDIO.ROUTING.CHAN1/2` location (temp file in the same directory, fsync, original permissions preserved, atomic rename, directory fsync; unrelated keys preserved; the legacy flat and hierarchical spellings removed in the same write; a persistent flock anchor — deleting the lock file after unlocking breaks mutual exclusion, found by the concurrency test). A backend refusal restores the GUI to the live mode and saves nothing; a failed save keeps the runtime change, reports it, and **Apply retries the save alone** (never reapplying the mode). On startup the configured selections seed the freshly started branches (the same live pathway; the legacy `pactl` backend's documented refusal carries the persisted mode).
- **Verified**: full workspace **830 passed / 0 failed**; the GTK suite under Xvfb **40 passed / 0 failed** (including the new status/no-rebuild/no-write test); `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings` clean; `tools/doc_check.py --quick`, `tools/example_config.py --check`, `asha-rust/scripts/extract_registry.py --verify` all green.

## 2026-11-28 — CI green round two, the always-reachable combiner section, Apply + Enter

- **CI (GitHub Actions)**: the lint job now installs the native GTK/PipeWire dev libraries (clippy `--all-targets` compiles the workspace — `glib-sys` needs `pkg-config` to find them); the integration job builds the release binaries (`--bins`) before the process-level tests, which spawn `mock_bluez`/the manager/ the sink from `target/release` (a fresh runner never sees the build job's target dir). The docs job's 15 findings fixed: five stale "702 registered" counts → 708, the frozen CLI surface gained the 6 registry flags the Rust manager already registers (`--dual-barrier`, the output-volume/combiner/sharing flags), the genuinely foreign flags (`--silence_hold`, `--user`, `--bins`) joined the checker's FOREIGN_FLAGS, the plan doc's stale volume-mode key name → the registered `AUDIO.OUTPUT_VOLUME_MODE`, the report's test paths made repo-relative, and the docs-index links that were root-relative in a docs/ file fixed — `doc_check.py --quick` fully green (88 files).
- **The combiner/audio-delay section is always reachable and OFF by default**: `AUDIO.COMBINER_ENABLED` now defaults to `false` (the manager holds the forwarding gates at startup — `engine_hold("startup-combiner-disabled")`), and the GUI section stays visible with its **Enabled** toggle reflecting the LIVE barrier state (the model reads `!barrier.status().held`), so the combined output is turned on and off on the go without a restart. The section no longer disappears when disabled, and the window refresh no longer rebuilds on the toggle (the structural fingerprint dropped `combiner_enabled`).
- **The Apply button is always there and Enter applies**: the section's Apply/Reset row is built unconditionally (the latency actions are now always wired by the app — `GTK.SHOW_LATENCY_CONTROLS` only gated the legacy standalone block, which no longer duplicates the section's controls), and an `EventControllerKey` on the section maps **Enter/KP_Enter to the same apply closure** the button takes (a refusal still restores the live values).
- **The section sizes like the latency block**: every row, the spins and the section itself expand to the window's full width (they line up with the volume controls below instead of huddling left).
- **Real device names**: the section's per-side rows show the devices' own aliases ("Left Aid"/"Right Aid"), not generic "Device 1/Device 2" (updated in place as devices come and go; "Left"/"Right" only while absent).
- **Close/reopen races fixed** (found while re-verifying): a model refresh no longer re-opens a user-closed window (only `open()` reopens — a telemetry refresh against a destroyed window is dropped), and the refresh path stopped calling `present()` on every refresh (a present storm could race the close's destroy). The process-level GUI tests serialize their X usage across test threads AND parallel test binaries via a BSD `flock` (std's record locks are per-process and did not serialize threads), with wider poll budgets for loaded runners.
- **Re-verified**: the full workspace suite **810 passed / 0 failed**; 39 GTK tests under Xvfb; `cargo fmt --check` clean; `cargo clippy --workspace --all-targets -- -D warnings` clean; `tools/doc_check.py --quick`, `tools/example_config.py --check` and `asha-rust/scripts/extract_registry.py --verify` all green.

## 2026-11-27 — CI green, the system-volume rename, the draggable sliders

- CI fixes: the toolchain file now installs the rustfmt/clippy components (the fmt job's auto-install was minimal-profile and lacked cargo-fmt); `asha-manager --version`/`-V` prints `asha-manager 0.0.1` and exits 0 (the workspace version is now 0.0.1); every clippy `-D warnings` violation in the tree was fixed (doc-list indentation, needless lifetimes, literal-bool asserts, Default-reassignment, dead code, complex types); the docs-consistency pins (extract_registry.py, example_config.json) were updated for the new registry keys and pass again.
- Naming: GnomeVolumeAuthority → SystemVolumeAuthority, VolumeMode::Gnome → System, AUDIO.OUTPUT_VOLUME_MODE spelling `gnome` → `system`. The implementation was always standard PipeWire/PulseAudio interfaces (node Props observation, the default-sink metadata, linear channelVolumes, the pulse cubic display conversion) — the naming no longer suggests a desktop-specific dependency.
- The horizontal sliders are properly draggable now: a refresh no longer rebuilds the whole grid (the rebuild destroyed the scale mid-drag — the volume write itself triggered the refresh, so every drag died instantly). Same-structure refreshes update the tracked widgets IN PLACE under an update lock (programmatic sets never fire the write channels; only real user gestures write); a structural change (the combiner section toggling) still rebuilds. Regression-tested: a refresh never writes, and the live slider still writes afterwards.
- New drag-regression assertions in the GTK combiner test; 39 GTK tests green under Xvfb; the full workspace suite green; clippy clean.

## 2026-11-27 — the Python combiner GUI restoration + GNOME volume integration

- Restored the PYTHON design's Audio Combiner and Audio Delay section (the original tree recovered into python/) integrated ABOVE the volume controls, live-toggleable without a restart (AUDIO.COMBINER_ENABLED).
- LEFT / RIGHT / BOTH channel selection per shared device: the duplication runs in the branch's capture path from a LIVE atomic (ChannelMode moved to asha-core); the packs sit next to each side's latency spin; changes take effect at the next quantum.
- Configurable sharing: AUDIO.SHARING_ENABLED/AUDIO.SHARING_COUNT (default 2, validated 1..=2, larger requests rejected explicitly); toggles drive the routing-gate hold/release.
- Unified volume policy: SOFTWARE (the new default) pins the hardware stage at maximum; HARDWARE pins the branch gain at unity; transitions are transactional with rollback.
- New GNOME mode (AUDIO.OUTPUT_VOLUME_MODE=gnome): GNOME owns the volume — the app observes the default sink (event-driven, epoch-guarded), mirrors the linear volume and mute to additional shared outputs (pulse-cubic conversion only for display), keeps software gain at unity, never falls back to software attenuation; the Output slider becomes read-only showing the observed level.
- Automatic latency: runtime toggle (PL engine set_enabled/is_enabled).
- Tests: 810 workspace-wide, 39 GTK tests under Xvfb, clippy clean.

## GUI repair, volume-control audit and GNOME integration investigation

- GUI: the original-design window now refreshes live on device events (the C++ `SetDevice*Callback` chain the port was missing); RSSI, Battery1 percentage, the device alias and confirmed per-device volumes flow into the window; unavailable telemetry shows an explicit `—`; the title row distinguishes searching ("No device found"), connected and removed states like the C++.
- Title: the registry defaults `GTK.WINDOW_TITLE`/`GTK.GATT_ONLY_TITLE` renamed to "ASHA Manager" (still configurable).
- Sliders: deterministic initialization from the coordinator's applied volume and the output controller's applied percent (no zero-start); every scale draws its numerical value; confirmed writes update the displayed value.
- Bluetooth: `BluezDevice.battery` + `ManagedObjects::battery_of` (org.bluez.Battery1, range-validated); the monitor converges Battery1 property changes; `ManagerEvent::DeviceAdded` carries `rssi`/`battery`.
- Lock: the singleton lock descriptor is now duplicated with `F_DUPFD_CLOEXEC` — a SIGKILLed instance no longer leaves the flock held by an orphaned sink child, restoring the clean-restart guarantee.
- Events: new `Event::DeviceTelemetry` (telemetry/confirmed-volume refresh trigger).
- Tests: battery parsing, feed telemetry, lifecycle telemetry, the GTK widget lifecycle test (searching → connected → updated → unavailable → removed → reconnected), and the existing suites — 803 passed workspace-wide.
- Reports: docs/GUI_BUG_REPORT.md, docs/OUTPUT_VOLUME_ARCHITECTURE.md, docs/CPP_RUST_COMPARISON.md, docs/GNOME_VOLUME_INVESTIGATION.md, docs/VERIFICATION_REPORT.md.

# Changelog

Notable user-visible changes. The engineering history (the Python→Rust
migration record and the per-phase reports) lives in the git history;
this file records what changed from a user's perspective.

## 2026-11 — the verification pass (fixes)

- The asha-sink's PipeWire stream now survives PipeWire 1.4's
  idle-pause: when no producer is linked, pw 1.4 transitions the node
  to PAUSED (pw <= 1.0 merely stopped delivering buffers), which used
  to run the legacy stop-on-pause path and tear the ASHA stream down
  (a sequence reset on every producer gap). Buffers with their own
  delivery thread (the `threaded*` variants — the production default)
  now ignore a PipeWire PAUSED by design: their delivery thread paces
  dry-ring silence, the sides keep streaming, and a quick resume
  continues in the same ring with no ACP Stop/Start. The pause/stop
  policy is unchanged for the algorithms that need the hold ticker.
  The live pipeline test's stream policy argument now matches the
  threaded buffer's own derivation (`ticker_feeds_silence=false`),
  which is what the aggregator produces for the default algorithm.

- `engine_release` (the release choke point's barrier step) treated
  "branch state unavailable" (the legacy backend's refusal) as a
  verification failure, which would have kept the legacy sink-side gate
  held forever. Unavailable now degrades exactly like the Phase H hold
  refusal: logged once, the sink-side gate remains the only forwarding
  gate; only a genuine not-ready (or the strict timeout) refuses.
- The three new registry entries were missing from the registry's
  `canonical`, `defaults` and `schema` maps (only `options` had them),
  which poisoned the config registry's lazy loader and cascaded into 31
  downstream test failures. All maps now carry the keys; the stale
  `registry_loads` pin (699, predating three phase-80 keys) is corrected
  to 705 with an accounting comment.
- The GUI output-volume slider gained the host automation path
  (`set_output_volume`) mirroring the device sliders, and the volume
  test now also asserts the third domain never writes through the
  stream or microphone channels.
- The asha-sink live-graph wait condition accepts both pw-dump property
  spellings (`"key": "v"` and `"key":"v"` — a pw-dump 1.4 formatting
  difference, not a semantic change).

## 2026-11 — the native dual-output backend (server-acknowledged)

- The native PipeWire backend is now REAL end-to-end (feature
  `pipewire`): every create/destroy/write is confirmed by a
  `pw_core_sync` round trip plus a graph observation before its `Ok`
  leaves `asha-audio/src/pw.rs` — the four former record-only stubs
  (loopback, combined, default-sink, volume) are implemented, and a
  failed verification now refuses instead of silently succeeding.
- `create_loopback` is an in-process branch (the module-loopback
  replacement): a capture stream from the side null-sink's monitor, a
  playback stream into the target, a lock-free ring, and a
  CLOSED-by-default branch gate (the sink's gate discipline).
  `create_combined` links the combined virtual sink into every slave
  with `link-factory` objects; a partial graph is never reported as
  complete. Live-verified against PipeWire 1.4.2 + WirePlumber 0.5.8:
  audio flows through both branches, both targets carry the same
  logical audio, HOLD silences both (zero NEW frames while held), and
  the full teardown leaves nothing behind
  (`asha-audio/tests/pw_live_routes.rs`).
- The strict dual-output barrier (`AUDIO.DUAL_BARRIER`, default
  `strict`): the StreamControlEngine's Phase H closes the routing
  gates FIRST, and the release choke point verifies every branch
  (present + streaming) before ANY gate opens. `independent` and
  `off` deliberately weaken the invariant and say so loudly.
- The combined physical-output volume (`AUDIO.OUTPUT_VOLUME_MODE`,
  default `auto`; `AUDIO.OUTPUT_VOLUME_DEFAULT`): one GUI "Output:"
  slider (the original-design window, throttled off the GUI thread)
  drives identical VERIFIED volume on both targets in hardware mode,
  or the identical in-process branch gain in software mode — never a
  mix; a failed hardware write transitions both to software safely.
  The GATT stream and microphone volume domains are untouched. The
  hardware claim comes only from a device route's hardware-flagged
  `channelVolumes` (never a successful submission alone): the
  null-sink test graph honestly reports software.
- `set_default_sink` writes the `default.audio.sink` metadata in the
  `{"name":...}` spelling WirePlumber adopts, with readback
  verification.

## 2026-11 — the dual-device audio architecture

- The original-design window's sliders WRITE: the stream volume
  (-128..0) posts the two's-complement byte through the same
  GattWriter the manual GATT queue uses (volume persistence
  included), the microphone volume (0..255) writes to the
  external-volume characteristic (new GATT.MIC_VOLUME_ID /
  GATT.MIC_VOLUME_SEC_ID settings), per side, with the C++
  PendingEvent coalescing (GTK.ORIGINAL_VOLUME_THROTTLE_MS) and the
  write on a worker thread off the GUI thread. Verified
  display-level under Xvfb (see TESTING.md).
- The original-design window is now the FAITHFUL C++ GUI port: the
  sink-name title, the HiSync `Id:` line, the `Reconnect Rssi` scale
  and the left/right device grids with HORIZONTAL Volume (-128..0)
  and Microphone (0..255) scales (vertical scales and the non-C++
  streaming line are gone). The latency controls are hidden by
  default; the new `GTK.SHOW_LATENCY_CONTROLS` (default false)
  appends the Python design's latency block (heading, two spin
  buttons, Apply/Reset) in the SAME window, wired to the same
  latency services the legacy window uses. Verified display-level
  under Xvfb (see TESTING.md).
- The original-design GTK window (the default `GTK.DESIGN`) actually
  shows now: its host presented the window without ever running a
  main loop (the window never mapped). It runs on a dedicated GUI
  thread with a map-verified open, destroy-on-close (the backend is
  unaffected), rebuild-on-reopen, and honors `GTK.WINDOW_TITLE`.
  Verified display-level under Xvfb (see TESTING.md).
- The audio routing operations now run behind one routing-backend
  boundary: the pactl backend (default, unchanged wire behavior) and a
  native in-process PipeWire backend (`AUDIO.BACKEND`,
  `AUDIO.NATIVE_FALLBACK_POLICY`). The native backend's registry/event
  path and real null-sink node creation (create + unload, live-verified
  against a private PipeWire 1.4.2/WirePlumber 0.5.8 graph) are in; the
  playback routes are not built yet, so the pactl backend stays the
  default.
- The two routing targets start, stop and reconcile concurrently with
  per-side outcomes and recovery; a failing side never tears down the
  healthy one (`AUDIO.START_CONCURRENT`, `AUDIO.START_MIN_SIDES`).
- Routing targets resolve by stable identity — name, description, the
  server default sink, or ASHA-aware auto discovery
  (`AUDIO.TARGET1_MODE`/`TARGET2_MODE`); stale resolutions are
  invalidated and re-resolved, never silently redirected.
- `AUDIO.ROUTING_MODE=separate` routes the left channel to one
  physical output and the right channel to another, independent of the
  ASHA G.722 codec.
- The manager reads each hearing aid's side (left/right) and pair id
  from the ASHA Read-Only-Properties characteristic and tracks
  per-device lifecycle records.
- The GUI can use the original C++-derived window design (fixed
  left/right device widgets, throttled volume sliders) or the Rust
  design (`GTK.DESIGN`); both share one services backend.
- The documentation was consolidated: phase reports and archives
  removed (git history retains them), the docs now describe the
  current implementation.

## Earlier

The application was ported from Python to Rust (manager, Bluetooth,
audio policy, GUI, sink); the G.722 codec is byte-exact against the
reference. See [HARDWARE_SUPPORT.md](docs/HARDWARE_SUPPORT.md) for the
hardware verification status — no over-the-air verification has been
recorded.
