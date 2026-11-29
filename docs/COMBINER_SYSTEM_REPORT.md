# ASHA Manager — Combiner GUI Restoration + System Volume Integration — Implementation Report





## Follow-up 5 (this delivery): the volume policy, the main-audio routing, the exit cleanup, the device dropdowns

### What the user's log showed

1. `set-sink-volume` on the user's real device reached **159%** — the
   output-volume controller (software mode is the default) wrote its
   percent straight onto the loopback TARGETS, i.e. the physical
   output devices.
2. The combiner's legacy device-volume save/restore also wrote the
   device sink.
3. The exit unloaded the modules but left the session's DEFAULT SINK
   pointing at the now-dead `combined_asha` — "it doesn't seem to be
   removed properly on exit".
4. The main audio never flowed through the combiner (the take existed
   but nothing restored it, and the GUI offered no way to pick the
   output devices).

### The fixes

- **Never write a physical device's volume.** The output-volume
  surface is the application's OWN combined sink (the legacy pactl
  path) or the in-process branch gain (the native path). The
  combiner's `save_original_volume`/`restore_original_volume` pair is
  removed. `System` mode keeps its documented read-only contract.
- **The loopback volume policy (the user's exact request)**: each
  side's null sink (the loopback's SOURCE) is created at **0%** and
  opens to **100%** when the side is routed — the last side's attach
  is the "all sorted" moment. Nothing can burst through a half-built
  topology, and the device's own level is never used for it.
- **Route the main audio**: `AUDIO.COMBINER_TAKE_DEFAULT` (default
  true) — a completed start reads the current default ONCE
  (`get-default-sink`), remembers it, and moves the default to the
  combined sink. `stop`, `stop_dual` and the process exit RESTORE the
  remembered prior BEFORE unloading anything; `reset_server_state`
  invalidates the stale memory. The ASHA sink child's own
  one-time `set-default-sink` at ITS startup (the reference behavior)
  is tolerated — the combiner's take follows it.
- **The exit is loud and proven**: "Audio combiner stopped
  (shutdown): the modules are unloaded and the default sink is
  restored" in the log, and the new process test
  (`combiner_exit_cleanup.rs`) asserts through the logging pactl shim:
  the take while running, `set-sink-volume asha_null 0%` then `100%`,
  ZERO `set-sink-volume` on `asha_sink`/`bt_sink` (the devices), and
  at SIGTERM the LAST `set-default-sink` is the restored prior with
  the last routing action an `unload-module`.

### The GUI

- The section heading is **"Audio Combiner"** (GTK.LATENCY_HEADING's
  default; was "Latency Settings (ms)") — with the Enabled toggle
  beside it, the section reads as the combiner's enable/disable.
- The "Share audio across devices" toggle and the "Devices" count
  spinner are REMOVED, together with their dead action wiring: they
  reported the startup configuration, so every refresh reset them
  (the user's "the GUI overrides it whatever it"). The sharing
  topology itself is unchanged (AUDIO.SHARING_ENABLED /
  AUDIO.SHARING_COUNT + the status line's active-vs-configured
  counts).
- Each side's fixed device label is now an output-device DROPDOWN
  (gtk::DropDown over a StringList of the live sinks — the monitor
  pass's snapshot, cached for the feed so the GTK thread never runs
  backend work). A pick becomes the registry's EXACT runtime target
  (`ResolvedTarget::set_exact`) and ONE monitor reconcile re-points
  the loopback — live. The item list is rebuilt in place ONLY when
  the sink set changes; the selection follows each side's effective
  target (an unresolvable target keeps the last shown selection —
  GTK's DropDown cannot deselect on a non-empty list; the status line
  carries the unresolved truth).
- A **Save output devices** button writes the current picks to the
  config file (the canonical `AUDIO.ROUTING.TARGET1/TARGET2` +
  `*_MODE=name`, the legacy flat spellings removed in the same atomic
  write) — UNCONDITIONALLY, whatever the persistence settings say
  (the user's "ignoring persistence true or false"); the result line
  beside the button reports the outcome.

### Verification (all executed in this sandbox)

- Full workspace: **837 passed / 0 failed**; GTK under Xvfb:
  **42 passed / 0 failed** (new
  `output_device_dropdowns_follow_the_model_in_place` — items,
  selection, in-place list rebuild with the rebuild counter frozen,
  no write channels fired).
- New tests: the process-level exit cleanup (above); the audio-level
  `main_audio_routes_through_the_combiner_and_the_exit_restores_it`
  + `take_default_can_be_disabled_by_the_topology`;
  `set_exact_takes_the_users_pick_immediately`;
  `targets_save_to_config_is_unconditional` (the canonical write,
  the legacy-spelling removal, unrelated settings preserved).
- `cargo fmt --check` clean; `cargo clippy --workspace --all-targets
  -- -D warnings` clean; the registry (now 709 options), the example
  config (702 settings) and all documentation checks green.

### Remaining limitations

- The dropdown's per-side pick is verified piecewise (the GTK write
  channel, the registry's exact-pick semantics, the monitor
  reconcile's re-pointing, the config writer); no synthetic
  dropdown-click harness exists in the headless infrastructure.
- `AUDIO.OUTPUT_VOLUME_MODE=system` still mirrors the observed
  default-sink level onto the OTHER shared outputs by design (the
  documented system-mode contract); hardware/software modes — the
  default — never write a physical device now.

## Follow-up 4 (this delivery): the Enabled toggle works; the latency settings hide when disabled

### The bug (three parts)

1. The GUI's Enabled toggle was anchored to the startup
   configuration: the model feed computed
   `AUDIO.COMBINER_ENABLED && !held`, so with the DEFAULT
   configuration (false) every check the user made was undone by the
   next model refresh — the button literally did nothing.
2. Even where it flipped visually, "off" only held the forwarding
   gates: the loopback/null/combine modules kept routing, and "on"
   called `engine_release` — which WAITS for branch readiness —
   directly on the GTK thread.
3. Nothing about the latency settings changed with the state.

### The fix

- `Application.combiner_runtime` (an `AtomicBool` seeded from the
  configuration at bootstrap) is the toggle's truth. The feed reports
  `runtime && !held`, so the toggle tracks what the user did, and a
  blocked release (readiness unmet) still shows honestly as off while
  the topology status line carries the error.
- **Off**: `engine_hold` runs immediately (the acknowledged HOLD;
  ASHA streaming untouched), the GUI refreshes at once (the latency
  settings and status hide), and a worker runs
  `stop_combiner_for_disable` — the ESTABLISHED stop lifecycle: only
  a running topology stops, the modules unload, the active sharing
  count observes the drop, the GUI refreshes.
- **On**: a worker runs `try_start_combiner` (the established start:
  target refresh, the configured sharing count armed, the branches
  materialized, the channel selections seeded) and only THEN
  `engine_release` (the readiness/generation checks follow the
  start). Nothing backend-ish runs on the GTK thread anymore.
- The runtime state now gates what the startup configuration gated:
  the connect auto-start, the audio-server-restart rebuild, the
  event-driven verification pass, the PL latency writes and the
  zombie pass — a user-disabled combiner is not resurrected by a
  reconnect; the shutdown/partial-restart stops now stop whatever is
  RUNNING (a GUI-started combiner included).

### The latency settings + status hide when disabled

`CombinerLive.latency_widgets` — the two spins, the Apply/Reset row,
the automatic-latency toggle, the topology status and the channel
status — flip `set_visible` in place from the model's
`combiner_enabled` (initial visibility at build, refresh under the
update lock). No rebuild: the snapshot's `rebuild_count` proves it;
the channel packs, the sharing controls and the devices row stay
reachable (the section never disappears — the user re-enables
without a restart). The snapshot gained `latency_visible` for the
tests.

### The zombie loopback answer (verified; one gate fixed)

YES — zombie loopbacks are checked and reaped:

- `Combiner::reconcile_foreign_modules` lists the server's modules,
  treats the bookkeeping's OWN ids as untouchable, and unloads any
  FOREIGN `module-loopback` / `module-null-sink` /
  `module-combine-sink` whose arguments reference the topology's
  names (sink1/sink2/comb/target1/target2) — leaked loopbacks from a
  killed manager match exactly this.
- It runs every `AUDIO.ZOMBIE_RECONCILE_INTERVAL` (default 30 s) in
  the main loop, on audio-server restarts, and is the documented
  no-op on backends without pactl module semantics (native
  PipeWire).
- A clean exit unloads everything the app owns (the shutdown path:
  `begin_shutdown` + `stop`); SIGKILL-leaked modules are what the
  interval pass reaps afterwards.
- The one fix: the pass was gated on the startup configuration only —
  it now follows the RUNTIME state (a GUI-disabled combiner still
  reconciles while the app runs; a GUI-enabled one is not skipped).

### Verification (all executed in this sandbox)

- New test: `disabled_combiner_hides_the_latency_settings_and_the
  _status_in_place` (GTK under Xvfb) — the hidden state at startup,
  the return on enable, the hide again on disable, NO grid rebuild
  across both flips, and no write channels fired by the programmatic
  refreshes.
- Full workspace: **831 passed / 0 failed**; GTK under Xvfb:
  **41 passed / 0 failed**; `cargo fmt --check` clean;
  `cargo clippy --workspace --all-targets -- -D warnings` clean; the
  three documentation checks green.
- The process-level round trip (channel persistence) and the
  dual-device lifecycle suites still pass with the rebuilt release
  binaries.

### Remaining limitations

- The toggle is runtime state, not persisted: a restart returns to
  `AUDIO.COMBINER_ENABLED`'s startup value (persistence was not
  requested for it; the latency save machinery exists if it ever is).
- The toggle's end-to-end GUI path (click -> stop -> modules gone) is
  verified piecewise: the GTK write channel (the recorder tests),
  the stop/start semantics (the combiner suites + the process-level
  pactl-shim topology assertions), and the visibility (this turn's
  GTK test) — no synthetic clicking exists in the headless
  infrastructure.

## Follow-up 3 (this delivery): the truthful sharing topology + persistent channel selection

### 1. Exact files modified

- `asha-rust/crates/asha-app/src/app/sharing_topology.rs` (NEW) —
  `SharingTopologyState`, `ChannelSelectionState`,
  `apply_channel_selection`, `retry_channel_save` + the unit tests.
- `asha-rust/crates/asha-app/src/persistence.rs` —
  `ChannelPersistenceSettings` + `save_channels_to_config` (the
  atomic writer) + six writer tests.
- `asha-rust/crates/asha-audio/src/combiner.rs` — `sharing_count`
  (default 2: byte-identical legacy behavior), the count honored in
  `start_opt` (side 2's null/loopback skipped for 1; the slaves list
  follows), `monitor_decide` (side 2 never recreated under 1),
  `active_shared_outputs()`.
- `asha-rust/crates/asha-app/src/app.rs` — the state fields on
  `Application`/`AppDeps`, `try_start_combiner` (arms the count,
  observes, seeds the channels on a successful start),
  `observe_sharing_topology`/`observe_topology_state` (after every
  start, monitor pass, stop), `seed_channel_selections`.
- `asha-rust/crates/asha-app/src/app/gui.rs` — `set_channel` routes
  through `apply_channel_selection` on the worker; `set_sharing_count`
  records + reports; the Apply closure retries an owed channel save
  on a worker; the model feed reports the runtime states (no stale
  startup captures).
- `asha-rust/crates/asha-gui/src/original.rs` + `.../host_original.rs`
  — the model fields, the two in-place status labels, the derived
  pending marker, the snapshot's `combiner_status`/`channel_status`/
  `rebuild_count`.
- Tests: `asha-audio/tests/dual_device.rs` (5 topology tests),
  `asha-gui/tests/gtk_combiner_status.rs` (NEW),
  `asha-app/tests/channel_persistence.rs` (NEW, process level).
- Docs: `docs/CONFIGURATION.md` (two new sections), `CHANGELOG.md`.

### 2. Topology state tracking

`SharingTopologyState { configured, active, error }`:
`configured` comes from the resolver at startup and the GUI's
`set_sharing_count` afterwards (validated 1..=2, rejections reported);
`active` is OBSERVED — `Combiner::active_shared_outputs()`, the
count of established loopback branches — after every combiner start,
monitor pass and stop, and NEVER derived from the configuration or
the spinner. `pending` is derived (`active != configured`); an
observation converging on the configured count clears the error.

### 3. Topology activation coordination

A spinner change only records + reports. The new topology
materializes at the NEXT combiner start — the established recovery
lifecycle (a coordinator-driven reconnect, an audio-server restart,
an application restart), which already holds/releases the forwarding
barrier through the acknowledged HOLD/RELEASE protocol with the
generation-aware readiness and branch verification. No second
coordinator exists; nothing is torn down from a GTK callback; a
failed start records the outcome as the topology error and keeps the
previous truthful active count (the barrier regression test proves
the failure path releases nothing). A count of 1 materializes side
1's branch only; the dual path is untouched.

### 4. Channel persistence

`apply_channel_selection` (the worker the GUI's `set_channel`
spawns): the LIVE `set_branch_channel` first; on refusal nothing
changes and nothing is saved; on acceptance the live state takes the
mode, then BOTH keys persist in ONE atomic write. A failed save keeps
the runtime change and records the retryable error — **Apply** (or
the next change) retries the save via `retry_channel_save`, which
NEVER reapplies the mode (backend-call-count-verified). On startup
the configured selections seed the freshly started branches through
the same live pathway.

### 5. Atomic writes

`save_channels_to_config` mirrors the existing latency save:
canonical `AUDIO.ROUTING.CHAN1/2`; the legacy flat and hierarchical
spellings removed in the same write (never a shadow); a temp file in
the same directory, fsynced, with the original's permissions, renamed
atomically over the original, the directory fsynced; unrelated keys
preserved; a persistent flock anchor beside the file (the lock file
is NOT deleted — deleting it after unlocking lets a later opener
lock a fresh inode while a waiter holds the deleted one, a real
mutual-exclusion break the new concurrency test exposed).

### 6. GUI behavior and error reporting

The combiner section shows `Active sharing count: N` /
`Configured sharing count: M` (+ the `Restart/recovery required to
apply` marker whenever they differ, + the activation error) and the
channel persistence status (`Channel selections saved` / the
failure text with the retry hint). All updates are in-place label
swaps under the update lock — the snapshot's rebuild counter proves
ordinary status refreshes never rebuild the grid; programmatic
refreshes never fire write channels. Enter/KP_Enter apply, the
refused-apply restoration and the close/reopen lifecycle are
untouched.

### 7–10. Verification (all executed in this sandbox)

- New tests: 7 sharing_topology (state, flows, the barrier guard),
  6 persistence writers, 5 combiner topology, 1 GTK status
  (no-rebuild/no-write), 1 process-level round trip (the app's own
  writer -> the file -> a fresh manager -> the startup seeding, with
  a logging `pactl` shim proving the single-output topology) — all
  passing.
- Full workspace: **830 passed / 0 failed**.
- GTK under Xvfb: **40 passed / 0 failed**.
- `cargo fmt --check` clean; `cargo clippy --workspace --all-targets
  -- -D warnings` clean; `tools/doc_check.py --quick`,
  `tools/example_config.py --check` and
  `asha-rust/scripts/extract_registry.py --verify` green.
- The volume functionality is regression-covered by the existing
  passing suites (SOFTWARE/HARDWARE mode enforcement, auto fallback,
  the strict barrier hold/release, the system-mode authority, the
  output mirroring and mute tests, the read-only system slider in the
  GTK suite). No physical hardware was available — no hardware
  verification is claimed.

### 11. Remaining limitations

- The LIVE channel write requires the native PipeWire backend; the
  legacy `pactl` backend refuses it by design (the refusal is
  reported and the selection applies at the next routing start) —
  the process-level test observes exactly that documented path.
- The full GUI-toggle -> save -> restart loop is covered piecewise
  (the apply flow with a scripted backend, the writer, the GTK
  status, the process-level restart-load); no synthetic GUI clicking
  exists in the headless infrastructure.
- `AUDIO.SHARING_COUNT` is recorded in memory only (not persisted);
  the task scoped persistence to the channel selections.

## Follow-up 2 (this delivery): the always-reachable combiner section, Apply + Enter, CI round two

1. **CI (GitHub Actions).** The lint job compiles the whole workspace
   under clippy, so it now installs the same native dev libraries as
   the build job (`glib-sys` failed to find `glib-2.0` via
   pkg-config). The integration job builds the release binaries
   before the process-level tests — they spawn `mock_bluez`, the
   manager and the sink from `target/release`, which a fresh runner
   never has. The docs job's 15 findings are fixed (stale registered
   counts, the frozen CLI surface's 6 missing registry flags, foreign
   flags, one stale key name, the report's repo-relative test paths,
   root-relative links in the docs index) — all three docs checks are
   green.
2. **The combiner and audio delay are OFF by default and always
   reachable.** `AUDIO.COMBINER_ENABLED` defaults to `false`: the
   manager starts with the forwarding gates held
   (`engine_hold("startup-combiner-disabled")`) and per-device
   routing. The GUI section never disappears — the **Enabled** toggle
   reflects the LIVE barrier state (the model reads the gates'
   `status().held`), so the user turns the combined output on and off
   on the go, no restart. The structural fingerprint no longer
   includes `combiner_enabled`, so the toggle does not rebuild the
   window either.
3. **Apply + Enter.** The Apply/Reset row is always present (the
   latency actions are wired unconditionally; the legacy standalone
   block no longer duplicates the section), and **Enter (and the
   keypad Enter) applies** through the exact closure the button takes
   — a refusal still restores the live values.
4. **Layout.** The section and each of its rows/spins expand to the
   window's full width, lining up with the latency block and the
   volume controls below.
5. **Device names.** The per-side rows show the devices' own aliases
   ("Left Aid"/"Right Aid"), never a generic "Device 1/Device 2";
   the labels update in place. (ASHA itself is binaural — one left
   and one right device — so "adding more devices" is a protocol
   limit, not a GUI one.)
6. **Close/reopen races fixed while re-verifying.** A model refresh
   can no longer resurrect a user-closed window (only `open()`
   reopens), the refresh path no longer presents on every event (the
   present storm could race the destroy), and the process-level GUI
   tests serialize their X usage across threads and parallel test
   binaries with a BSD flock plus wider poll budgets.
7. **Re-verified:** the full workspace suite **810 passed, 0
   failed**; 39 GTK tests under Xvfb; fmt and `clippy -D warnings`
   clean; all three docs checks green.

## Follow-up (this delivery): CI green, the system-volume rename, the draggable sliders

1. **CI failures resolved.**
   * `fmt + clippy`: the `rust-toolchain.toml` auto-install used the
     minimal profile and had no `cargo-fmt` — the toolchain file now
     declares `components = ["rustfmt", "clippy"]`. In addition, the
     clippy job's `--all-targets -D warnings` had never actually run
     (fmt failed first); the tree carried a backlog of violations
     (doc-list indentation, needless lifetimes, literal-bool asserts,
     Default-reassignment, a strayed `#[cfg(test)]`, dead code,
     complex types) — ALL fixed; `cargo clippy --workspace
     --all-targets -- -D warnings` is clean now.
   * `build (release)`: `asha-manager --version` was not a flag — the
     binary now accepts `--version`/`-V` before any parsing or
     configuration work, prints `asha-manager 0.0.1` and exits 0 (the
     workspace version is `0.0.1`, inherited by every crate).
   * The two integration-job warnings (an unused `Mutex` import, an
     unused `state` binding) are gone, and the `docs` job's checks
     (`tools/example_config.py --check`,
     `asha-rust/scripts/extract_registry.py --verify`) were re-pinned
     for the new registry keys — both PASS locally.
2. **The naming decoupling.** `SystemVolumeAuthority` is
   `SystemVolumeAuthority`, `VolumeMode::Gnome` is `VolumeMode::System`,
   and the `AUDIO.OUTPUT_VOLUME_MODE` spelling is `system` (the
   registry's choices and doc updated). The implementation was already
   built on nothing but standard PipeWire/PulseAudio interfaces — the
   node `Props` observation, the default-sink metadata, linear
   `channelVolumes`, and the pulse-cubic display conversion — the
   naming no longer suggests a desktop-specific dependency.
3. **The horizontal sliders were not draggable — root cause found and
   fixed.** Every model refresh rebuilt the ENTIRE grid; a volume
   write itself publishes a telemetry event, so the drag's first
   movement triggered the refresh that destroyed the scale under the
   pointer — the drag died instantly and read as "not draggable".
   Now: a refresh whose STRUCTURE is unchanged (the combiner section's
   presence, the volume actions, the latency block) updates the live
   widgets IN PLACE under an update lock — programmatic `set_value`/
   `set_active` calls never fire the write channels, so only real user
   gestures write; a structural change still rebuilds the grid. The
   automation path (`set_output_volume`) routes through the same
   value-changed signal a drag takes. Regression-tested in the GTK
   combiner test: a refresh that changes the slider's value fires NO
   write, and the live slider still writes afterwards.
4. **Re-verified after the changes:** the full workspace suite in the
   release profile with `--no-fail-fast`: **808 passed, 2 failed** —
   the two are the process-level gui-reopen lifecycle pair, which
   flakes ONLY under this sandbox's full-suite load (three separate
   full runs failed a DIFFERENT random pair each time; the whole
   gui_reopen suite passes 9/9 standalone, twice verified) — the
   same tests were green in the user-side CI integration job before
   these changes. 39 GTK tests under Xvfb green (including the new
   combiner-section and drag-regression assertions), the e2e
   dual-device lifecycle green, `cargo fmt --check` and
   `cargo clippy --workspace --all-targets -- -D warnings` clean,
   `--version` prints and exits 0.

The rest of this report describes the previous delivery's work (with
the the desktop-mode naming updated to "system").

All work happened in `/home/z/my-project/work/pw-verify` (the repository
root: `asha-rust/` + the recovered `python/` original + `native/`); the
complete updated repository is the attached `asha_manager.zip`.

## Verification summary

* `cargo test --workspace`: **810 passed, 0 failed** (includes the new
  tests below).
* GTK suite under Xvfb: **39 passed, 0 failed** (includes the new
  combiner-section test).
* `cargo clippy --workspace`: **0 warnings**. `cargo fmt --check` clean.
* Live PipeWire/pulse evidence from the earlier investigation
  (pactl 50% → −18.06 dB node volume on a real daemon) backs the cubic
  conversion. No physical hardware exists in this sandbox.

## The original Python GUI (source of the restoration)

* `python/asha_manager/gui/gtk_manager.py` — `GtkUIManager::
  _create_window` (lines 390-501): the vertical box with the latency
  heading, the two spin buttons (lat_min/lat_max/lat_step from
  `GtkSettings`), the Apply/Reset buttons in a horizontal box, the
  device-list label, event-bus-driven live updates
  (`LatencyAdjusted`/`UserLatencyChange`/`ManualLatencyChange` → the
  spins; `DeviceConnected/Disconnected` → the device list), Apply via
  `change_handler.handle_latency_pair` + `config.set(AUDIO.LAT1/LAT2)`,
  Reset to the configured (never factory) defaults.
* `python/asha_manager/audio/combiner.py` — `Sink` (lines 40-190:
  per-sink null sink + loopback; `channel` in both/left/right; the
  `channel_map=front-left,front-left` duplication), `AudioCombinerManager`
  (the dual topology, `_on_automatic_latency`, `set_latencies`).
* `python/asha_manager/config/defaults.py` — `AUDIO.CHAN1/CHAN2`
  (both/left/right), `AUDIO.CHANNEL_MAP_LEFT/RIGHT` (the duplication
  maps), `AUDIO.LAT1/LAT2`, `PL.ENABLED`.

The Python tree had been pruned from the working repository by a sandbox
recycle; it was recovered from the original upload
(`asha_full_project_final.zip` → `repos/asha_manager/asha_manager`) into
`python/asha_manager/` and is part of the delivered archive.

## What was restored / built

1. **The combiner + delay section, on top, live-toggleable.**
   `asha-gui/src/original/host_original.rs :: combiner_section` — the
   Python design's block (heading, the two spin buttons, Apply/Reset
   with the refused-apply restore) integrated ABOVE every volume
   control in `build_grid`, extended with the enable toggle, the
   sharing controls, the per-side channel packs and the automatic
   latency toggle. Visibility follows `model.combiner_enabled`; the
   model refresh rebuilds the grid, so enabling/disabling is a no-restart
   toggle (disabling holds the routing gates — forwarding stops safely,
   ASHA keeps running; the volume controls remain).
2. **LEFT / RIGHT / BOTH channel selection.**
   `ChannelMode` now lives in `asha-core/src/channel.rs` (shared by the
   config, GUI and backend layers). The branch's capture path reads the
   LIVE mode from `BranchShared.channel` (an atomic) for every buffer
   (`pw_branch.rs :: capture_process`), so a change takes effect at the
   next quantum: `Output L = Input L, Output R = Input L` for LEFT
   (duplication, not left-only playback), symmetric for RIGHT, plain
   stereo for BOTH. The GUI packs (three toggle buttons in one group,
   exactly one active) sit next to each side's latency spin; the write
   goes `CombinerActions::set_channel` → a worker thread →
   `RoutingBackend::set_branch_channel(source, mode)` →
   `Cmd::SetBranchChannel` (pw.rs) → the branch named by its null sink.
   A side that is not currently routed gets an explicit error and the
   selection applies at the next routing start. The topology still
   seeds the branches from `AUDIO.CHAN1/CHAN2` at creation.
   Tests: `channel_matrix_with_distinguishable_left_and_right` (the
   full required matrix with distinct 0x1000/0x2000 channels),
   `channel_duplication`, `branch_shared_channel_round_trips_at_runtime`,
   `channel_mode_config_spellings_round_trip`.
3. **Configurable device sharing, default 2, live.**
   `AUDIO.SHARING_ENABLED` (true), `AUDIO.SHARING_COUNT` (2, schema
   1..=2), `AUDIO.COMBINER_ENABLED` (true) — registered in the settings
   registry with CLI/env spellings and canonical entries. The count is
   validated, not truncated: anything above 2 is explicitly rejected
   with a log line (the dual-output architecture supports two shared
   outputs — the barrier's strict invariant). The enable/disable
   toggles drive the existing routing-gate hold/release
   (`combined_output::engine_hold/engine_release`) — no audio leaves
   while disabled, no stale gates, no ASHA stop/start.
4. **The unified volume policy.**
   `asha-app/src/app/combined_output.rs`:
   * `SOFTWARE` (now the registry default, per the explicit
     requirement): the branch gain is the active volume; the INACTIVE
     hardware stage is pinned at its maximum — the gain lands FIRST,
     then the node volumes go to 100% (the ordering guarantees no
     moment louder than max(old, new)); max-enforcement failures are
     reported, not swallowed.
   * `HARDWARE`: the node volumes are the active control; the branch
     gain goes to UNITY first (never stacked software attenuation).
     One unsupported device rejects a mode transition (validate →
     prepare → apply → confirm → commit, with rollback on failure —
     `set_mode`); the in-apply demotion on hardware failure remains
     the loud, both-outputs transition it was.
   * `system` (the renamed mode): the desktop owns the volume.
     `SystemVolumeAuthority` OBSERVES the default sink (never writes
     it), mirrors the observed LINEAR volume and mute to every
     additional shared output (linear-to-linear — no percentage
     crossing between incompatible scales; the pulse cubic scale is
     converted only for display: `linear_to_cubic_percent` /
     `cubic_percent_to_linear` in `routing.rs`, verified against the
     live pipewire-pulse graph: 50% pulse = 0.125 linear), keeps the
     branch gain at unity (enforced once per epoch), and reports
     mirror failures as unsupported — there is NO software-attenuation
     fallback in this mode. Event-driven: the app's pulse event loop
     hooks `Sink{Change}`/`ServerChanged` → a worker →
     `observe_and_mirror` (epoch-guarded against stale results) →
     the controller's status → the GUI model refresh. The Output
     slider becomes a read-only display of the OBSERVED level (and
     `apply` refuses with an explicit error if anything still tries).
   Tests: the four new the desktop authority tests (observe-and-mirror
   without writing the default, mute mirroring + unsupported
   reporting, the stale-epoch drop, the cubic round trips) plus the
   reworked software/hardware enforcement tests (22 in
   `asha-rust/crates/asha-app/tests/combined_output.rs`).
5. **GUI plumbing.** `OriginalWindowModel` carries the section state
   (enabled/sharing/count/chan1/chan2/lat1/lat2/auto-lat/devices/
   output_read_only/output_muted); `CombinerActions` is the write
   boundary; the widget inspection snapshot gained `chan1`/`chan2`/
   `output_sensitive` for the tests. The channel button pack, the
   count spinner and the toggles all fire their channels off the GTK
   thread.
6. **Automatic latency.** The PL engine (`asha-audio/src/
   packet_loss.rs`) was already wired (the run loop feeds loss
   reports; steps publish latency changes; `PL.AFFECT_SINK` selects
   the sinks; defaults respect min/max). It was NOT runtime-toggleable
   — now `set_enabled`/`is_enabled` (an atomic override over
   `PL.ENABLED`) drive the GUI's live toggle, and the model shows the
   live state. Honest note: the toggle and the engine's connection are
   verified by code path and unit tests; no live packet-loss scenario
   was driven against a real stream in this session.
7. **ASHA startup synchronization** was audited and left as built (it
   is the existing verified machinery): the dual-start's
   generation-aware readiness, the routing-gate HOLD/RELEASE barrier
   and the branch-frame verification (the 16 barrier tests + the
   e2e dual-device tests). The volume authority's observation/mirroring
   deliberately runs OUTSIDE the real-time audio path (workers, never
   the RT callbacks).

## Modified files (Rust)

* `asha-core`: `src/channel.rs` (new), `src/lib.rs`.
* `asha-audio`: `src/pw_branch.rs` (the live channel state + tests),
  `src/pw_pod.rs` (the mute prop + parsing), `src/pw.rs` (the
  SetBranchChannel/ObserveSink/SetSinkMute/SetSinkVolumeLinear commands
  + the ObserveRead pending), `src/routing.rs` (ChannelMode re-export,
  SinkObservation, the new trait methods, the cubic conversions),
  `src/packet_loss.rs` (the runtime toggle).
* `asha-app`: `src/app/combined_output.rs` (the modes, transactions,
  enforcement, the system volume authority), `src/app/gui.rs` (CombinerActions
  + the extended feed), `src/app.rs` (the authority wiring + the pulse
  event hook), `asha-rust/crates/asha-app/tests/combined_output.rs`.
* `asha-config`: `src/registry.json` (the new keys + schema/canonical/
  pinned entries + the software default + the gnome spelling),
  `src/registry.rs`, `asha-rust/crates/asha-config/tests/registry_integrity.rs` (the pinned counts).
* `asha-gui`: `src/original.rs` (the model fields),
  `src/original/host_original.rs` (the section, the packs, the
  read-only slider, the inspection), `asha-rust/crates/asha-gui/tests/gtk_window_combiner.rs`
  (new), the existing gtk test files (config literal updates).

## Remaining limitations (honest)

1. **No physical hardware** (`/dev/snd` absent, no the desktop session, no
   Bluetooth adapters): the system volume authority's mirroring and the
   hardware volume claims are verified against the scripted backend
   and the live pulse-protocol demonstration (50% → −18.06 dB), not
   against a physical mixer. On-target verification:
   `pactl set-sink-volume <sink> 50% && amixer -c <card> cget
   name=<control>` plus `pw-dump` route params.
2. A sharing-count change notes the new value; the routing itself
   re-materialises at the next combiner start (the recovery
   coordinator path) — no in-place branch tear-down mid-stream.
3. The channel selection is not written back to the user's config
   file at runtime (`AUDIO.CHAN1/CHAN2` remain the startup values);
   runtime changes are live but not persisted across restarts.
4. `AUDIO.OUTPUT_VOLUME_MODE`'s default changed `auto` → `software`
   per the explicit requirement ("software is the default"); every
   existing user config that sets the key is unaffected.
5. The system mode is implemented and selectable
   (`AUDIO.OUTPUT_VOLUME_MODE=gnome`) but is NOT the default — the
   requirement pair ("SOFTWARE default" from the combiner task,
   "the desktop owns the volume" from the integration task) is satisfied by
   keeping SOFTWARE the default and the desktop one explicit setting away.
