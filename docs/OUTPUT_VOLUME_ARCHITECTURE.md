# The Third Volume Control — "Output" — Complete Architecture Report

This report traces the **Output** slider from the GTK widget to the actual
audio operation, answering the architecture questions and documenting the
`auto` / `hardware` / `software` modes as the code actually implements
them. Everything below was read from the current tree (paths are inside
`asha-rust/` in the delivered archive) and cross-checked against the live
PipeWire graph where the sandbox allows.

The window has three **independent** volume domains, plus the microphone
domain inside the first:

| Slider | Domain | Range | Where it lands |
|---|---|---|---|
| Left/Right `Volume:` | ASHA stream volume (GATT) | −128..0 (two's-complement byte) | The hearing aid's ASHA volume characteristic |
| Left/Right `Microphone:` | ASHA external mic volume (GATT) | 0..255 | The hearing aid's external-volume characteristic |
| `Output:` | Physical output volume | 0..100 (150 = pactl-style amplification headroom) | The two physical playback targets (device volume or branch gain) |

No slider writes another slider's domain: each has its own
`VolumeActions` channel, its own `PendingEvent` throttle instance and its
own backend path (`asha-gui/src/original/host_original.rs ::
device_grid` / `build_grid`; verified by
`asha-gui/tests/gtk_window_original_volume.rs` — "an output write never
becomes a stream-volume write").

---

## The complete execution path

```
GTK Output Scale (0..100, value drawn)
  asha-gui/src/original/host_original.rs :: build_grid, row 4
      connect_value_changed → PendingEvent::post
      (the C++ DeviceWidget::PendingEvent port: first change of a burst
       applies immediately; later changes coalesce and apply ONCE with
       the LAST value after GTK.ORIGINAL_VOLUME_THROTTLE_MS, default 500 ms)
        ↓ (GUI thread, no backend I/O)
VolumeActions::set_output_volume(i64)          [asha-gui, the boundary]
  provided by asha-app/src/app/gui.rs :: setup (the `volume` block, ~line 481)
        ↓ spawns the short-lived `gtk-output-volume` worker
OutputVolumeController::apply(percent)         [asha-app/src/app/combined_output.rs:495]
  clamps to 0..=150, reads the current target list
        ↓ apply_inner (line 505)
mode dispatch (AUDIO.OUTPUT_VOLUME_MODE: auto | hardware | software)
        ↓
RoutingBackend trait                          [asha-audio/src/routing.rs]
  ├─ hardware:  set_sink_volume_percent(target, percent)  per target
  ├─ software:  set_branch_volume(linear)
  └─ probe:     probe_output_volume(targets)
        ↓ the native backend (AUDIO.BACKEND=native*)
asha-audio/src/pw.rs — the command loop on the PipeWire thread
  ├─ Cmd::SetSinkVolume   → bind_node(target) → node.set_param(Props,
  │     channelVolumes=[linear;channels]) → sync_then →
  │     Pending::VolumeWritten READBACK verification (pw.rs:996-1035)
  ├─ Cmd::SetBranchVolume → for_each_branch(branch.shared.set_gain)
  │     (pw.rs:1149; the gain is applied per-frame in the branch
  │      forwarding loop, asha-audio/src/pw_branch.rs :: apply_gain)
  └─ Cmd::VolumeProbe     → delta-write-then-restore readback + the
        device-route hardware check (pw.rs:1056, probe_advance)
        ↓
PipeWire node Props (channelVolumes) / in-process branch gain
        ↓
the two physical output targets
```

The legacy backend (`AUDIO.BACKEND=legacy`) maps the same controller
calls onto `pactl set-sink-volume <target> <percent>%` argv
(`routing.rs :: PactlBackend`, wire-compatible with the original Python
combiner; per-call verified by the backend's readback where the legacy
path supports it).

---

## Answers to the architecture questions

1. **What objects does the Output slider control?** The two *physical
   playback targets* the dual-output router resolved (the sink names in
   the target registry, `set_targets` is called with
   `reg.target1/target2.effective_name()` after every routing start —
   `asha-app/src/app.rs` ~2663). In hardware mode it writes those target
   **device nodes'** Props; in software mode it writes the app's own
   **branch playback gain**. It never touches the ASHA device, its GATT
   characteristics, or the microphone domain.

2. **Does it control the PipeWire sink volume?** Yes, in two of its
   three mechanisms: `HardwareBoth` and `LegacySinkVolume` both set the
   *sink* volume of each physical target (the native path via the node
   `Props` param; the legacy path via `pactl set-sink-volume`). The
   `SoftwareBoth` mechanism deliberately does not — it stays inside the
   application's branch gain.

3. **Does it control the volume of individual output nodes?** The
   hardware path binds each target's node individually
   (`pw.rs :: bind_node`) and writes each node's Props — one write per
   physical output, identical value. It does not touch the per-stream
   volume of unrelated applications' streams.

4. **Does it control both outputs in dual-output mode?** Yes, by
   construction: `apply_inner` iterates *all* targets
   (`apply_hardware`, combined_output.rs:547) or all branches
   (`Cmd::SetBranchVolume`'s `for_each_branch`). The policy is
   **both-or-nothing** (see the modes section).

5. **Does it change hardware mixer volume?** Only when the target's
   *device route* actually carries hardware volume. The write itself is
   a PipeWire node `Props` (channelVolumes) submission — what that
   translates to depends on the node: for an ALSA device node whose
   active route has hardware-flagged channelVolumes (the ACP/hardware
   mixer marker), PipeWire maps the Props onto the device route volume,
   which drives the ALSA mixer element; for a virtual/null sink the very
   same write is the node's software gain. The controller refuses to
   *claim* hardware mode without verifying this (question 14 below and
   the probe description).

6. **Does it change software playback gain?** Yes in `SoftwareBoth`
   mode: `set_branch_volume(linear)` stores the gain in each branch's
   shared state (`pw_branch.rs :: set_gain`, clamped 0..4, atomic) and
   the branch forwarding loop multiplies every frame
   (`apply_gain(bytes, gain)`, pw_branch.rs:503-522) before the frames
   leave for the target. This is *inside the application's streams*,
   upstream of the target device.

7. **Does it use PipeWire node properties?** Yes — hardware mode is
   literally a `SPA_PARAM_Props` pod with `channelVolumes` submitted on
   the target nodes (`pw.rs:996-1035`, `props_pod(&[linear; channels])`),
   verified by readback.

8. **Does it use ALSA mixer controls?** Not directly — never an
   `amixer`/ALSA-API call from this application. Hardware mixer control
   happens *through* PipeWire: the node Props → device route → (ACP) →
   the ALSA mixer element. That is the same path GNOME/WirePlumber use
   (see the GNOME report).

9. **Does it use a hardware volume API?** No proprietary API. The
   hardware claim is established by the probe
   (`Cmd::VolumeProbe :: probe_advance`): a verified delta-write /
   restore round trip on each target node *plus* the device route's
   hardware flag. `hardware: true` requires the route itself to carry
   hardware-flagged `channelVolumes` (`routing.rs ::
   TargetVolumeCaps`, doc at line 246: "a successful parameter
   submission alone never qualifies (node gain may be adapter
   software)").

10. **Before or after the audio is duplicated?** Both, depending on the
    mode — and that is the architectural point: hardware mode sets the
    volume **after** duplication (each physical target's own device
    volume); software mode sets it **at** the duplication point (the
    identical gain inside each branch stream, so both copies attenuate
    identically). Either way the ASHA-side audio (what the hearing aids
    receive) is not part of this domain at all.

11. **Does it affect the ASHA audio path?** No. The ASHA domain is the
    GATT stream-volume characteristic written by the per-side sliders
    (`gui.rs :: set_stream_volume` → the manual GATT writer), persisted
    by the volume sync (`ASHA.SINK_VOLUME`). There is no shared state
    between the two domains (constraint 7/9 respected).

12. **Does it affect microphone volume?** No — the microphone domain is
    the GATT external-volume characteristic on its own slider and
    throttle.

13. **Does it affect the GNOME system volume slider?** No direct
    coupling in either direction: the app writes target *node* volumes,
    not the default-sink metadata, and never touches GNOME's gsettings.
    What GNOME *displays* can reflect the same node volume if GNOME's
    selected sink is one of the targets (the overlap is inherent to
    there being one physical node; the GNOME report analyses the
    resulting interactions in detail).

14. **One output supports hardware volume and the other does not?**
    `probe_says_hardware` requires **every** target to report
    `node_verified && hardware` (combined_output.rs:528-541). One
    non-hardware target demotes the whole apply to the software branch
    gain on *both* branches — the **hw-both-or-sw-both** policy. This is
    enforced in runtime code, not just documentation: it is the `Auto`
    arm of `apply_inner` and the test
    `combined_output.rs`'s suite covers it
    (`hardware volume failed … transitioning BOTH outputs to software`
    — the scripted-backend test that failed the hardware write and
    asserted the software fallback).

15. **An output disconnects while a change is pending?** The `PendingEvent`
    coalesces to the last value; when it fires, the controller operates
    on the *current* target list (locked per apply). A vanished target
    fails its write; in hardware mode that failure transitions both
    outputs to software (which needs only the app's own branches);
    failing everything reports `Failed(...)`, which the GUI logs and the
    displayed percent stays at the last successfully applied value (the
    status only advances on a completed apply — `apply` sets
    `st.percent` from `apply_inner`'s mechanism, and `Failed` is a
    mechanism, so a failed apply's percent is recorded as requested but
    the mechanism line shows the failure; the routing-start re-apply
    then re-drives the targets when they exist again).

16. **The PipeWire backend restarts?** `on_audio_server_restarted`
    (app.rs:1142-1160) resets the combiner's bookkeeping, calls
    `output_volume.on_routing_restarted()` — which drops the cached
    probe (line 625: the probe cache and node volume state are stale) —
    and rebuilds the topology; the dual-start completion re-applies the
    last logical percent through the freshly resolved targets
    (`output_volume.apply(output_volume.status().percent)`,
    app.rs ~2673). The branches are re-materialised with the gates
    closed and the barrier opens them.

17. **Does the configured volume survive application restart?** The
    *default* does (`AUDIO.OUTPUT_VOLUME_DEFAULT`, registry default
    100), and it seeds the controller (`from_resolver`,
    combined_output.rs:436-446). A runtime change made with the slider
    is **not persisted** across an application restart — no config
    write exists for it (in contrast to the ASHA stream volume, which
    the volume sync persists). This is a documented gap, not silently
    changed (constraint 5: no silent default changes; adding persistence
    would be a behaviour change to propose, not smuggle in).

18. **Requested or acknowledged value in the GUI?** Both, in sequence:
    during a drag the scale shows the *requested* position (pure GTK
    state, throttled to the backend at 500 ms coalescing); the backend
    write verifies (hardware: Props readback; software: in-process
    branch state) and the controller's `status()` then holds the
    *applied* percent and mechanism; the GUI's device-event refresh
    re-feeds the slider from `status().percent`, so the display
    converges on the acknowledged value. A failed apply surfaces as the
    `[GUI] output volume failed: …` log line (the `Failed` mechanism).

---

## The modes (`AUDIO.OUTPUT_VOLUME_MODE`)

| Mode | Resolution | Runtime behaviour |
|---|---|---|
| `auto` (default) | `VolumeMode::Auto` | Probe every target once (cached until a routing restart or re-materialization invalidates it). **Hardware only when every target's probe reports `node_verified && hardware`** — i.e., each target node exists, accepted a verified delta write, and its *device route* carries hardware-flagged channelVolumes. Otherwise the identical branch software gain. |
| `hardware` | `VolumeMode::Hardware` | Force the verified node-volume write on every target. A failure on **either** output transitions **both** to software (safe ordering: the software gain lands first; the partially-written node volumes are left alone — dropping them could only attenuate further, never amplify — `apply_hardware`, combined_output.rs:547-576). |
| `software` | `VolumeMode::Software` | Force the identical in-process branch gain on every branch (`set_branch_volume`). If the backend has no branch gain (the legacy pactl backend), fall back to the pactl sink-volume percent on both targets (`LegacySinkVolume`). |

**Is `hw-both-or-sw-both` actually enforced by runtime code?** Yes, at
three points: (1) `probe_says_hardware` requires *all* targets
(`probe.targets.iter().all(|t| t.node_verified && t.hardware)`); (2)
`apply_hardware` falls back to `apply_software` on *any* per-target
failure — and logs the transition; (3) the probe itself never equates "the
Props write succeeded" with hardware (the route flag is the only
hardware claim). The scripted-backend tests in
`asha-rust/crates/asha-app/tests/combined_output.rs` exercise each arm,
including the demotion transition.

**A verified claim, not an assumed one.** Hardware mode does not merely
*request* the hardware property: `Cmd::SetSinkVolume` finishes with
`Pending::VolumeWritten`, which compares the node's read-back volumes
against the written ones after the server round trip; the probe adds the
delta-then-restore write. An unverified or refused write is an error, and
`HardwareBoth` is only ever returned for a fully verified apply.

---

## The report table

| Item | Answer |
|---|---|
| GUI widget | `asha-gui/src/original/host_original.rs :: build_grid` — the `Output:` row (row 4): `gtk::Scale` 0..100, step 1, `round_digits(0)`, value drawn right of the fill; insensitive when the app provides no write channel |
| Initial value | `OriginalWindowModel.output_volume_percent` ← `OutputVolumeController::status().percent` (the last applied, seeded from `AUDIO.OUTPUT_VOLUME_DEFAULT`) via the feeder closure in `asha-app/src/app/gui.rs` (the `model_feed`); `set_value` runs before `connect_value_changed`, so initialization never writes |
| Configuration | `AUDIO.OUTPUT_VOLUME_MODE` (auto/hardware/software, default auto), `AUDIO.OUTPUT_VOLUME_DEFAULT` (default 100), `GTK.ORIGINAL_VOLUME_THROTTLE_MS` (default 500), `AUDIO.BACKEND` (native-preferred/legacy), `AUDIO.DUAL_BARRIER` (the routing gate, orthogonal) |
| Event handling | `connect_value_changed` → `PendingEvent::post` → `VolumeActions::set_output_volume` → the `gtk-output-volume` worker thread → `OutputVolumeController::apply` |
| Throttling | The C++ `PendingEvent` port (500 ms): the first change after an idle window applies at once; drag bursts coalesce; the trailing write carries the LAST value. Verified by `gtk_window_original_volume.rs` |
| Backend | Rust only: `asha-app/src/app/combined_output.rs` (the controller) → `asha-audio/src/routing.rs` (the trait + legacy pactl backend) → `asha-audio/src/pw.rs` (the native PipeWire command loop). No Python, no subprocess in the native path |
| PipeWire | The target nodes' `SPA_PARAM_Props` — `channelVolumes = [linear; channels]` — submitted via `pw_stream`/proxy `set_param`, verified by readback (`Cmd::SetSinkVolume`, pw.rs:996) |
| Hardware mode | The verified node-volume write on every physical target; the hardware claim additionally requires the device route's hardware-flagged channelVolumes (the probe) |
| Software mode | The identical in-process branch gain: `branch.shared.set_gain(linear)` → `apply_gain(bytes, gain)` per frame in the branch forwarding loop (pw_branch.rs) |
| Auto mode | The cached probe decides per apply; `hw-both-or-sw-both` (all targets must verify hardware, else software on both) |
| Dual output | Both targets receive the identical value in either mode; the policy guarantees they never diverge across mechanisms |
| Restart | `on_routing_restarted` invalidates the probe; the dual-start completion re-applies the last percent through the fresh targets (app.rs ~2663-2680); the audio-server restart path resets the whole combiner |
| Failure | Per-target errors are collected; hardware failure demotes both to software; total failure returns `Failed(...)` — logged, shown in the mechanism, no fake success |
| GUI feedback | Requested during the drag (GTK state), converged to the applied percent by the refresh path; the mechanism line is logged per apply (`[OUTPUT-VOLUME] …`) |

**Conversion note.** `percent_to_linear` is `percent / 100.0` — a *linear*
scale (routing.rs:776). This is a deliberate, documented divergence from
pactl's cubic UI curve: 50% here is −6.02 dB of gain, not pactl's
−18.06 dB. The GNOME report covers the interaction of the two scales.
