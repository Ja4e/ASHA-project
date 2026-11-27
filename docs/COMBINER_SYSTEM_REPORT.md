# ASHA Manager — Combiner GUI Restoration + System Volume Integration — Implementation Report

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
   `tests/combined_output.rs`).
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
  event hook), `tests/combined_output.rs`.
* `asha-config`: `src/registry.json` (the new keys + schema/canonical/
  pinned entries + the software default + the gnome spelling),
  `src/registry.rs`, `tests/registry_integrity.rs` (the pinned counts).
* `asha-gui`: `src/original.rs` (the model fields),
  `src/original/host_original.rs` (the section, the packs, the
  read-only slider, the inspection), `tests/gtk_window_combiner.rs`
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
