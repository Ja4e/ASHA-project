# Testing

What is tested, how to run it, and what the current results are.
**All Bluetooth in the automated suite is mocked** — the mock BlueZ
service (`asha-mock-bluez`) serves real D-Bus interfaces on a private
bus, but it is not a radio. A passing suite is not an over-the-air
claim. See [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md).

## Commands

```bash
cd asha-rust

cargo test --workspace # everything below except the noted categories
cargo test -p asha-app --lib # unit: Coordinator, cooldown, delay, removal, config
cargo test -p asha-app --test lifecycle # process-level lifecycle (spawns asha-manager + mock_bluez)
cargo test -p asha-app --test gui_reopen_lifecycle # GUI under Xvfb
cargo test -p asha-bluetooth # bus-level tests against the in-process mock
cargo test -p asha-sink # sink protocol tests
cargo test -p asha-g722 # byte-exact G.722 differential tests
cargo test -p asha-protocol # ASHA frame + volume byte tests
```

GUI/lifecycle process tests need `Xvfb` and a display; without one the
display-gated tests report `SKIPPED: No display` on stderr and return
(a self-skip **counted as a pass** on a dev machine — the harness
captures their output, so read the durations, or rerun with
`-- --nocapture`, to tell a self-skip from a real run). **This is NOT
the whole story**: under `ASHA_REQUIRE_DISPLAY=1` (every CI step that
promises a display) a missing display is a hard RED failure, and under
`ASHA_REQUIRE_LIVE_PW=1` a missing-or-dying PipeWire graph likewise —
see "GUI skip semantics" below for the full three-state discipline and
the CI contract (zero `SKIPPED_GUI:` hits in a required-mode log).

Tests that need a **live isolated PipeWire graph**
(`pw_live*`, plus `sink_process`, `asha-sink-app`'s `process*`,
`gui_reopen_live_graph`) start a private daemon + WirePlumber via
`asha-rust/crates/asha-sink/tests/common/live_graph.rs` — but only when
the runtime binaries
(`pipewire`, `wireplumber`, `dbus-daemon`, `pw-cat`, `pw-dump`,
`pw-metadata`) are installed. When they are missing, each such test
prints `NOT RUN:... Not installed` on stderr and returns, which the
harness likewise counts as a pass. **A plain `cargo test --workspace`
on a minimal/headless machine therefore does NOT exercise the live
PipeWire path.** Set `ASHA_REQUIRE_LIVE_PW=1` to make an unavailable
graph a hard failure (the verification mode), and run `pw_live_soak`
explicitly with `-- --ignored` (the minutes-long live soak; the two
`pw::tests` microbenchmarks are also `#[ignore]`d mock-environment
timing probes, and `pw_dual_debug` is an `#[ignore]`d diagnostic dump).
`pw_integration`
connects to an already-running daemon socket
(`$PIPEWIRE_TEST_SOCKET` or `$XDG_RUNTIME_DIR/pipewire-0`); it
self-skips when none is reachable — and likewise treats that as a
hard failure under `ASHA_REQUIRE_LIVE_PW=1` .

## Categories

| Category | What it covers | Where |
| --- | --- | --- |
| Unit | coordinator decisions, cooldown, connection-delay engine, removal policies, config loader/validator, logging | `--lib` per crate |
| Integration (in-process bus) | manager registrations, discovery, connect/disconnect, GATT, pair gate, reconnect, terminal classification, removal idempotency | `asha-bluetooth/tests/*` |
| Integration (process level) | full `asha-manager` process against the standalone mock bus: Device flow, primary loss, restart, lock lifecycle, ON_CONNECT_FAILURE production path, GUI close/reopen under Xvfb | `asha-app/tests/*` |
| Differential (Python↔Rust) | config precedence, CLI flag surface, registry structure, G.722 bytes, ASHA payloads, volume bytes — Rust outputs compared against the recorded Python oracle behaviour | spread across crates (`config_differential`, g722, protocol tests) |
| Protocol byte-level | G.722 frame bytes, ASHA audio packet layout, volume trigger byte | `asha-g722`, `asha-protocol` |
| GUI lifecycle | open/close/reopen, simultaneous reopen, shutdown-during-reopen, SIGUSR2 | `asha-app/tests/gui_reopen_lifecycle.rs` |
| Live PipeWire | the real sink against a real (private) PipeWire instance | `asha-sink` `pw_live*` (self-skip as pass when the graph binaries are absent; `ASHA_REQUIRE_LIVE_PW=1` = verification mode; `pw_live_soak` `#[ignore]`d) |
| Hardware / over-the-air | **not automated; partial single-aid hardware validation recorded 2026-12-18** (adapter OFF/ON, BlueZ restart, reconnect, shutdown, STREAMING/`AudioStatus OK`; no second aid/combiner or soak) | manual, see [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md) |

## Documentation validators

```bash
python -B tools/doc_check.py # every Markdown file vs registry + paths + claims
python -B tools/example_config.py --check # config.example.json vs registry
python -B asha-rust/scripts/extract_registry.py --verify
```

## Current result (this tree)

Recorded from the release-qualification run on 2026-12-18 with Rust
1.100.1, PipeWire 1.6.12, WirePlumber 0.5.21, and the live-graph /
display gates in required mode:

```bash
cd asha-rust
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a cargo test --workspace --locked
# and with the pipewire feature surface enabled:
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a \
  cargo test --workspace --locked \
  --features asha-app/pipewire,asha-audio/pipewire,asha-sink/pipewire
```

- **1514 passed, 0 failed, 3 ignored** on the default workspace
 surface; **1598 passed, 0 failed, 4 ignored** on the pipewire-feature
 surface. The default surface's 3 ignored tests are the two
 `pw::tests` mock benchmarks and the minutes-long `pw_live_soak`; the
 feature surface additionally ignores the `pw_dual_debug` diagnostic.
- **The live PipeWire tests genuinely executed inside these runs**:
  `pw_live_audio`, `pw_live_pipeline` (both stream/reconnect and
  device-restart tests), `pw_live_perf`, `pw_live_resample`,
  `pw_live_resilience`, `pw_integration`, `pw_live_routes` and
  `pw_live_registry`, plus the app/sink process suites. No live or GUI
  test self-skipped under the required-mode environment variables
  (`ASHA_REQUIRE_DISPLAY` / `ASHA_REQUIRE_LIVE_PW`).
- The minutes-long `pw_live_soak` was exercised explicitly with
  `ASHA_REQUIRE_LIVE_PW=1` (30 s gate run: 1504 packets, 0 drops,
  callback max 61 us, RSS 13976→14168 kB); the full two-minute default
  is available via `cargo test -p asha-sink --features pipewire
  --test pw_live_soak -- --ignored --nocapture`.
- All byte-level differential suites, the removal/delay/cooldown
  policy suites, the bus-level Bluetooth integration suites, the lock
  lifecycle, the ON_CONNECT_FAILURE production-path test and the full
  lifecycle suite passed. Rust coverage in the same environment is
  recorded in [COVERAGE.md](COVERAGE.md).
- **GUI tests were executed for real under Xvfb** with
  `ASHA_REQUIRE_DISPLAY=1`: `gui_lifecycle`, `gui_reopen_lifecycle`
  (9/9 real close/reopen cycles), `gtk_window`, `gtk_reopen_state`,
  `gtk_window_gatt_only`, the original-design window suites, and
  `gui_reopen_live_graph` (inside a live isolated PipeWire graph).
  (In a display-less run the display-gated tests self-skip, as
  disclosed above — **unless `ASHA_REQUIRE_DISPLAY=1` is set**.)
- Partial single-aid hardware validation was also run on 2026-12-18;
  see [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md) for the exact scope
  and remaining unverified gates.

#### GUI skip semantics (updated r20 follow-up)

A display-gated GUI test has THREE distinct outcomes, and they must
never be conflated:

1. **Run** — a display exists (`$DISPLAY` reachable); the test
   executes for real.
2. **Self-skip (a counted pass)** — no display and
   `ASHA_REQUIRE_DISPLAY` is unset: the test prints the greppable
   marker `SKIPPED_GUI: no display (run under xvfb-run)` and returns.
   This is the HEADLESS DEV MACHINE case: skipping is correct there.
3. **Hard failure** — no display and `ASHA_REQUIRE_DISPLAY=1`:
   the test panics "ASHA_REQUIRE_DISPLAY=1 but no display". This is
   the CI/GUARANTEE case: the CI integration job sets
   `ASHA_REQUIRE_DISPLAY=1` under `xvfb-run`, so a broken Xvfb, a
   clobbered `$DISPLAY` or a renamed gate can never silently turn
   the GUI suite green-by-skipping. Grep a CI log for
   `SKIPPED_GUI:` — zero hits is the CI contract.

The same tri-state discipline applies to the live PipeWire gate
(`ASHA_REQUIRE_LIVE_PW=1`) and, in the sink-app containment suites,
the isolated-graph gate added in the r20 follow-up: CI sets the
REQUIRE variable in the jobs that PROMISE the environment; dev
machines leave it unset and keep the honest skip.

#### The mid-run PipeWire death (T4 closing)

The containment suite has one more skip shape than the display gate:
the graph CAN come up and the sink still die on
`PipeWire runtime failed to start` before the fault injection lands
(the `skipped_no_pw` classifier). Under `ASHA_REQUIRE_LIVE_PW=1`
that path is a hard failure too — a required run that could not
actually run must stay RED, not convert into a skipped pass. The
asymmetry is pinned by the `required_mode_turns_pw_failure_into_a_
hard_failure` negative-control test: required mode panics on the
classifier, optional mode keeps the honest skip, and a non-PipeWire
failure is NEVER a skip in either mode.
### GUI follow-up (this delivery)

The original-design window (the default `GTK.DESIGN`) had a real bug
found on a user machine: the host presented the window and returned,
but NEVER ran a main loop, so the window never mapped (and the widget
was dropped on return) — the log line "GTK4 window opened" was a lie.
The host now runs the window the same way the legacy host does: ONE
dedicated GUI thread owning a `glib::MainLoop`, an honest open (waits
for the window's actual MAP), close = destroy (gone from the X
server, backend unaffected), reopen = rebuilt with a freshly fed
model, `destroy` = the GUI thread stops. The window title follows
`GTK.WINDOW_TITLE` (the `--gtk-window-title` CLI lands there), the
C++ reference's "ASHA Devices" is the fallback.

New: `asha-gui`'s `gtk_window_original` (display-gated; X-level
verification through libX11 — the viewable-window COUNT proves the
window really maps, closes and reopens; a window no loop iterates
never maps). Verified under Xvfb:

- `gtk_window_original` 1/1 (map -> close -> gone -> reopen -> map ->
  destroy), `gtk_window`, `gtk_reopen_state`, `gtk_window_gatt_only`
  1/1 each (legacy design, no regression), `gui_lifecycle` 2/2,
  `gui_reopen_lifecycle` 9/9 (real close/reopen cycles through the
  full app, including the second-instance SIGUSR1 reopen and five
  close/reopen cycles on the same backend).
- The X test client tolerates windows vanishing mid-tree-walk (the
  destroy-on-close races it by design).

### Original-design window content follow-up (this delivery)

The original-design window (`GTK.DESIGN=original`, the default) now
ports the C++ reference FAITHFULLY: the sink-name title ("No device
found" until a device reports), the `Id:` + HiSync hex line, the
`Reconnect Rssi` scale, and the fixed left/right device grids —
label columns (Name/Battery/Rssi) with HORIZONTAL Volume (-128..0)
and Microphone (0..255) scales (the previous port used vertical
scales and a non-C++ "streaming state" line). The sliders DISPLAY
the live values: there is no runtime stream-volume write channel in
this application (the sink's `--volume` is configured at spawn; the
manual GATT queue is the legacy window's path) — the documented
divergence.

The latency controls are HIDDEN by default. The new
`GTK.SHOW_LATENCY_CONTROLS` (default false; CLI
`--gtk-show-latency-controls`) appends the PYTHON design's latency
block — the heading, the two spin buttons, Apply/Reset with the
refusal-restore semantics — BELOW the device grids in the SAME
window (volume + latency together), wired to the same latency
services the legacy window's Apply/Reset use. The legacy design is
unchanged (its latency block keeps the audio-combiner gate).

New: `asha-gui`'s `gtk_window_original_latency` (display-gated,
X-level map/destroy/reopen proof for the volume+latency window).
Verified under Xvfb: `gtk_window_original` 1/1 (volume-only default)
and `gtk_window_original_latency` 1/1; `gtk_window`,
`gtk_reopen_state`, `gtk_window_gatt_only` 1/1 each (legacy, no
regression); app-level `gui_lifecycle` 2/2 and
`gui_reopen_lifecycle` 9/9; `asha-app` lib 120/120, `asha-gui` lib
20/20; `cargo fmt --check` and `cargo clippy` clean; doc_check,
example_config and hierarchy_doc current with the new setting (the
registry, config.example.json, HIERARCHY.md and the CLI surface all
carry `GTK.SHOW_LATENCY_CONTROLS`).

### The original-design sliders WRITE (follow-up follow-up)

The original window's volume and microphone sliders now write like
the reference C++ (`Side::SetStreamVolume` / `SetMicrophoneVolume`):
the stream byte (-128..0, two's complement) goes through the SAME
GattWriter the manual GATT queue uses (per-side ASHA volume
characteristic — `GATT.VOLUME_ID`/`VOLUME_SEC_ID` by the device's
primary/secondary type — with the volume persistence), the
microphone byte (0..255) is a plain manager write to the
external-volume characteristic (new `GATT.MIC_VOLUME_ID`/
`MIC_VOLUME_SEC_ID`, the C++ `EXTERNAL_VOLUME` UUID default). The
write runs on a short-lived worker thread (the GTK thread never
blocks on the D-Bus write) and targets the device its column
displays (the lifecycle registry's ASHA identity side bit —
`side_mac`). Rapid bursts coalesce on the ported C++
`PendingEvent` (the `GTK.ORIGINAL_VOLUME_THROTTLE_MS` window, 500
ms default: first change writes at once, the trailing edge writes
once with the last value). The "Reconnect Rssi" scale stays
display-only: the reference C++ shipped its write commented out and
this application has no RSSI-threshold consumer.

New: `asha-gui`'s `gtk_window_original_volume` (drives
`set_volume` — the SAME value-changed signal a drag takes — and
asserts the per-side/per-control writes, the burst coalescing with
the LAST value, the clamping, and that a closed window stops the
writes), and `side_mac` unit tests in `asha-app`. One environment
note: the sandbox recycle between sessions had emptied the
`phase66-debs` sysroot the linker searches; the GTK dev symlinks
were restored from `pw-daemon-sysroot` (the release binary and the
mock rebuild cleanly again).

Verified under Xvfb: `gtk_window_original_volume` 1/1;
`gtk_window_original`, `gtk_window_original_latency`, `gtk_window`,
`gtk_reopen_state`, `gtk_window_gatt_only` 1/1 each; app-level
`gui_lifecycle` 2/2 and `gui_reopen_lifecycle` 9/9 (the rebuilt
release binary); `asha-app` lib 122/122 (including the `side_mac`
tests), `asha-gui` lib 20/20; fmt and clippy clean; the
`--gatt-mic-volume-id` / `--gatt-mic-volume-sec-id` flags parse;
doc_check, example_config and hierarchy_doc current (702
registered, 695 in config.example.json).

### Re-verification on a Debian package stack (this delivery)

The live suites were re-run on a differently-provisioned runtime
(pipewire 1.4.2 + WirePlumber 0.5.8 from Debian trixie packages, same
libpipewire 1.4.2), with `ASHA_REQUIRE_LIVE_PW=1`:

- **PASS:** `asha-audio`'s `pw_live_registry` (the registry/event path
  AND the backend's own null-sink node: create -> registry New ->
  snapshot -> unload -> registry Remove), `asha-sink`'s
  `pw_live_resample` (2/2: the 48 kHz graph delivered through the SPA
  resampler with format, channel-separation, fidelity, continuity and
  buffer-accounting checks), the explicit 120 s `pw_live_soak` (RSS
  flat, 0 drops, bounded callback, stable fd count),
  `pw_live_perf` (2/2) and `pw_live_resilience` (1/1).
- **FAIL (pre-existing, environment-dependent):** `pw_live_audio`
  3/5 and `pw_live_pipeline` 1/2. Both fail IDENTICALLY on the
  unmodified source this delivery started from, so they are not a
  regression of this tree: the bit-exact zero-loss alignment of the
  native-rate suite depends on the graph implementation's priming
  behavior (this stack's audioconvert drops ~510 samples at stream
  start; the stack that recorded the results above delivered them
  all). The cross-rate resample suite, which asserts the same
  invariants modulo the resampler, passes on both stacks.
- All headless suites (config, core, audio, gui, protocol, g722,
  hardware, bluetooth incl. a fixed terminal-classification
  regression, app lib) pass; `cargo fmt --check` and `cargo clippy`
  are clean on both feature combinations.

- **Explicit live verification , all under
 `ASHA_REQUIRE_LIVE_PW=1` with `--nocapture`:** every `pw_live*`
 target, `pw_integration` against the harness daemon, the 120 s soak
 (6003 packets, RSS flat, 0 drops) and the GUI live-graph test —
 15 live tests, all passed, none self-skipped. The availability gate
 was negative-tested: With the runtime removed from `PATH` and
 `ASHA_REQUIRE_LIVE_PW=1`, the tests FAIL (never silently pass).
- An earlier suite attempt on the identical tree saw one
 of the two environment-sensitive lifecycle tests fail; the
 root-caused mechanism (the sampled `SINK_WAIT_TIMEOUT` racing the
 20 s assertion deadline) is documented below — and fixed in this
 phase (deterministic config-file fixture).
- **Environment hygiene matters for these suites:** a run attempted
 while ~120 private `dbus-daemon` instances leaked from a previous
 interrupted run hung indefinitely in the bus-level tests; after the
 stale daemons were killed, the identical binaries completed the full
 suite in minutes. If bus-level tests "run for over 60 seconds",
 check for leftover `dbus-daemon` processes before suspecting the
 code.
- **Former environment-dependent flake (two lifecycle process tests) —
 fixed in.**
 `lifecycle_device_flow_survives_primary_loss_without_reconnect` and
 `lifecycle_primary_loss_with_reconnect_requests_restart_not_exit`
 used to be flaky in a verification environment with no audio stack.
 Root cause (established by a live reproduction): With
 neither `pactl` nor an ASHA sink executable available, every
 combiner (re)start waits out the **sampled**
 `AUDIO.ROUTING.SINK_WAIT_TIMEOUT` — default `random:15.0,25.0`
 seconds — before reporting `TargetMissing`, and the queued device
 events are only logged after that wait (the audio-start sequence
 runs on a background thread that holds the combiner lock for the
 whole wait; the main loop's `combiner_stop` — and therefore the
 "disconnected" decision logging — is serialized behind it). The
 tests wait 20 s for the "disconnected" line, so a sampled timeout
 in the upper half of the range delayed the line past the deadline.
 ** fix (deterministic, production untouched):** both tests
 now pin the timeout through the configuration file — the documented
 production override path — via a `static:1.0` fixture
 (`tests/lifecycle.rs::with_sink_wait`); the registry default, the
 sampler and every production code path stay as they were. A new
 regression test
 (`lifecycle_disconnect_during_in_flight_sink_wait_is_processed_once_it_completes`,
 fixture `static:10.0`, disconnect injected mid-wait) pins the
 mechanism itself: The start outcome and then the queued disconnect
 are both processed, in that order, the application survives the
 interleaving, and the disconnect is genuinely held behind the
 in-flight wait. Ten consecutive runs of the full lifecycle suite
 passed on the fixed tree. The same blocking still occurs at runtime
 when `pactl` is on `PATH` while no audio server is reachable (each
 `pactl` call then waits out its per-command timeout inside the same
 wait) — that is production behavior, unchanged and intentional.
- GUI tests require Xvfb; on a headless CI they must be started under
 `xvfb-run` or a manual `Xvfb:99` plus `DISPLAY=:99` (`xvfb-run`
 additionally needs `xauth`, which minimal containers may lack) or
 they fail to open a display (the failure is then environmental, not
 a regression).

## The 30-second timeout inventory (Task 10-C, r20 follow-up)

Every `Duration::from_secs(30)` in the tree, with purpose and
justification. The central distinction: a **safety deadline** must be
generous (its job is to bound a hang so the suite stays red instead
of hanging forever — it never measures health), while a **performance
regression detector** must be tight (its job is to FAIL when the
normal path got slower). Every value below is a safety deadline; the
performance-regression detectors in this tree are tighter and
separate (e.g. the microbench `#[ignore]`d probes, the packet-gap
assertions in the process tests).

### Production code (5 sites — shipped bounds, not test waits)

| Site | What it bounds | Why 30 s |
| --- | --- | --- |
| `asha-audio/src/pw.rs` `CALL_TIMEOUT` | A synchronous PipeWire method-call answer | A healthy graph answers in <10 ms; the bound exists for cold-start graph reconfigurations, not to detect slowness. Configurable (`AUDIO.PIPEWIRE_CALL_TIMEOUT_S`, r17) — lowering it aborts legitimate reconfigurations. |
| `asha-audio/src/combiner.rs:1911` | The wait before an abandoned connect attempt is retried by the event-driven recovery | The outer bound of the shipped recovery policy; a retry LOOP guard, never a health measurement. |
| `asha-core/src/lock.rs:1488` `safety_net` | A state-file takeover while a peer instance may still be flushing | Peer flushes can take seconds; 30 s is the outer bound before the new instance proceeds. Production takeover semantics. |
| `asha-sink/src/buffer.rs:772` `STALL_RESTART_FLOOR` | Minimum gap between stall-triggered restarts | A rate limiter for the CoC escalation ladder: tight values turn normal CI jitter into restart storms. The 30 s IS the shipped policy, not an observation. |
| `asha-sink/src/buffer.rs:992` | The starve window that arms the zombie-recovery path | Pairs with `STALL_RESTART_FLOOR` as the shipped stall policy; a device that grants no credits for 30 s is beyond any ACP write. |

### Test code (45 sites — hang bounds on conditions that complete in ≪1 s)

All test-side 30 s values share ONE shape: poll a condition that
completes in well under a second on healthy code, bound the poll so a
regression trips at 30 s and the suite stays RED (never hangs the CI
runner), and the in-code justification comment is
`[Task 10-C justification]`. The distribution:

| File | Sites | What waits |
| --- | --- | --- |
| `asha-app/tests/hw_lifecycle_failures.rs` | 15 | `wait_lane_idle` / process-exit deadlines around injected hardware-op failures |
| `asha-app/tests/pw_node_concurrency.rs` | 10 | node-lane idleness after concurrent PW node events |
| `asha-app/tests/hw_op_identity.rs` | 6 | hardware-op identity under retry |
| `asha-app/tests/pw_node_dispatch.rs` | 5 | dispatch-lane drain after PW dispatch |
| `asha-sink-app/tests/process.rs` | 4 | real sink process startup/exit bounds |
| `asha-app/tests/sink_process.rs`, `channel_persistence.rs`, `combiner_exit_cleanup.rs` | 3 | manager SIGTERM exit / channel persist / combiner cleanup |
| `asha-app/tests/hw_lifecycle_failures.rs:405` + `asha-audio/tests/pw_live_routes.rs:206` + `asha-sink-app/tests/process_timing.rs` | 3 | live-graph route settlement, process timing envelope |

None of these is a performance detector: if the underlying operation
took even 5 s the suite would still pass — by design. Performance
regressions are caught by the envelope assertions inside the tests
(packet gaps, wake counts, byte-identity), which fail long before a
30 s deadline is reached.

## What is explicitly NOT covered

- Real hearing aids, real adapters, real over-the-air audio. No
 hardware-in-the-loop evidence exists in this repository.
- Distribution packaging (`rpm`/`deb`) and desktop integration files
 (`.desktop`, icons) — not implemented.
- Long-running soak/stress behaviour beyond what the suites exercise.
