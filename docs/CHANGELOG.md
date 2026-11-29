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
reference. See [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md) for the
hardware verification status — no over-the-air verification has been
recorded.
