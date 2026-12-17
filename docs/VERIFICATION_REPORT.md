# Verification Report

## r20 release qualification (2026-12-18, Rust 1.100.1)

Environment: Linux host, kernel `7.4.0-rc6-1-mainline`, Rust
1.100.1 (LLVM 23.1.7), PipeWire 1.6.12, WirePlumber 0.5.21, GTK4,
Xvfb, BlueZ active on USB `hci0` with one physical ASHA hearing aid
(device MAC redacted) for the partial hardware pass.

Commands executed on the release-qualification tree:

```bash
cd asha-rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets \
  --features asha-app/pipewire,asha-audio/pipewire,asha-sink/pipewire -- -D warnings
cargo build --release --locked
cargo build --release --locked \
  --features asha-app/pipewire,asha-audio/pipewire,asha-sink/pipewire
./target/release/asha-manager --version   # asha-manager 0.0.1

# Required-mode full suites (Xvfb + live isolated PipeWire; no silent skips)
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a \
  cargo test --workspace --locked
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a \
  cargo test --workspace --locked \
  --features asha-app/pipewire,asha-audio/pipewire,asha-sink/pipewire

# CI-specific sink-app suites
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a \
  cargo test -p asha-sink-app --features fault-injection --test panic_containment
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a \
  cargo test -p asha-sink-app --test panic_injection_gated
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a \
  cargo test -p asha-sink-app --test process

# Documentation validators
python3 -B tools/example_config.py --check
python3 -B asha-rust/scripts/extract_registry.py --verify
python3 -B tools/doc_check.py

# Release archive gate + reproducible extraction build
bash asha-rust/scripts/make_release_archive.sh <out.zip> .
python3 -B asha-rust/scripts/check_archive_clean.py <out.zip>
# extraction: rm -rf target; cargo build --release --locked; cargo build --release --locked -p asha-mock-bluez
# extraction: ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 xvfb-run -a cargo test --workspace --locked
```

Results:

- **fmt + both Clippy feature surfaces:** clean, exit 0.
- **Release builds (default + pipewire features):** clean; version
  smoke prints `asha-manager 0.0.1`.
- **Default workspace required-mode suite:** **1514 passed, 0 failed,
  3 ignored**.
- **All-feature workspace required-mode suite:** **1598 passed, 0
  failed, 4 ignored**. The 4 ignored tests are the two `pw::tests`
  microbenchmarks, the minutes-long `pw_live_soak` (also exercised
  separately with required live mode), and the `pw_dual_debug`
  diagnostic (also executed separately). No GUI or live-PipeWire test
  self-skipped.
- **Sink-app CI suites:** `panic_containment` 7 passed,
  `panic_injection_gated` 1 passed, `process` 5 passed.
- **Docs validators:** `config.example.json` 727 settings up to date;
  registry 734 options verified; `doc_check.py` checked 86 Markdown
  files, all current.
- **Release archive:** 6.6 MB, 1052 entries, `check_archive_clean.py`
  **CLEAN**; the negative controls rejected both a planted
  core/pycache/`.git` archive and a VCS-only (`.git/config`) archive.
  Extracted tree with empty target built `cargo build --release
  --locked` cleanly (`asha-manager 0.0.1`; extracted
  `asha-manager` SHA-256 `f9c16731c7dcfce279227692ceec3418b50e2250365373ba1200f5814d8894c6`,
  `asha-sink-app` SHA-256
  `b5327541af795ffd61c592b5b458d412b1f93b67b5afa125690fae897e1e4b7d`),
  and the extracted tree passed the required default workspace suite
  **1514 passed, 0 failed, 3 ignored**.
- **Coverage:** recorded in [COVERAGE.md](COVERAGE.md) — source paths
  under `*/src/`: **82.98% lines** (55,388 / 66,751), **83.41%
  regions**, **80.65% functions**; all covered crate files including
  test sources: **85.02% lines**. The coverage snapshot run was
  **1596 passed, 0 failed, 4 ignored** before the two final test-only
  additions.
- **Hardware:** partial single-aid validation only (adapter OFF/ON for
  65 s, rapid OFF/ON cycles, power-off during in-flight Connect,
  BlueZ daemon restart, shutdown while OFF/Connect-pending, and sink
  `STREAMING` with aid `AudioStatus OK`). Reconnect/routing/combiner
  limitations and the unverified H5/H6 gates remain as documented in
  [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md).
- **Release-qualification fixes in this round:** portable direct-child
  timeout probes (no temp-dir symlink execution; no parallel token
  collision), fixed live `pw_live_pipeline` test-double state delegation
  (and re-enabled it), enabled live `pw_live_routes` / `pw_live_registry`
  under required mode, made `pw_live_perf`'s counter-balance check
  signed (no u64 snapshot underflow), accounted for the 100 ms loopback
  latency in the live routes hold residual bound, excluded root `.git`/
  `target`/cache/coverage artifacts from release archives, and rejected
  VCS/coverage metadata in the archive validator.

## r16 re-verification (2026-12-11, Rust 1.100.1)

The r16 round bumped the pinned toolchain to Rust 1.100.1 and
re-ran the full CI workflow against the r15+r16 patched tree:
fmt --check, clippy --workspace --all-targets -D warnings,
release --locked build + `asha-manager --version`, unit suites,
integration suites (mock BlueZ, Xvfb), the three docs checks, and
the pipewire-feature job — all green. The report below is the
original 1.100.0-era verification record and is kept unchanged.

---
Environment: Linux sandbox (no physical Bluetooth adapters, no `/dev/snd`,
no GNOME session — see "Hardware tests" for what this excludes), Rust
1.100.0, GTK 4.18.6 (gtk4-rs 0.9), PipeWire 1.4.2, WirePlumber 0.5.8,
Xvfb for display-gated tests, mock BlueZ D-Bus for device paths.

## Commands executed (the verification chain)

```
cargo check --workspace
cargo fmt                       # clean, no diff after the final pass
cargo clippy --workspace        # 0 warnings, 0 errors
cargo test --workspace          # 803 passed, 0 failed (final sweep)
DISPLAY=:99 cargo test -p asha-gui --features gtk          # all gtk test binaries
DISPLAY=:99 cargo test -p asha-app --test gui_lifecycle
DISPLAY=:99 cargo test -p asha-app --test gui_reopen_lifecycle -- --test-threads=1
cargo test -p asha-app --test dual_device_lifecycle        # end-to-end, mock BlueZ
cargo build --release --bins                                # all binaries
```

Live PipeWire/WirePlumber runs (Phase 3 evidence): started `pipewire`
+ `wireplumber` with the sandbox sysroot, loaded
`libpipewire-module-protocol-pulse` into the daemon, drove it with a real
`pactl` 17.0 client (`load-module module-null-sink`, `set-default-sink`,
`set-sink-volume 50%`, `get-sink-volume`, `set/get-sink-mute`), inspected
nodes and params with `pw-dump`/`pw-cli`/`pw-metadata`. Details and
outputs: `GNOME_VOLUME_INVESTIGATION.md` §1.

## Build results

* `cargo check --workspace` — clean.
* `cargo build --release --bins` — clean; produced `asha-manager`,
  `asha-sink-app`, `mock_bluez` (and the rest).
* Warnings: none from `cargo clippy --workspace`.
* `cargo fmt --check` clean after the final formatting pass.

## Test results (exact)

* Full workspace (`cargo test --workspace`): **803 passed, 0 failed**
  (the final sweep; an intermediate run that reported 636/1 was a stale
  build artifact — an outdated `registry.json` fingerprint in the shared
  target cache, cleared by rebuilding `asha-config`) across all crates (122 asha-app lib incl. the new telemetry/feed
  tests, 16 combined-output, 2 dual_device_lifecycle end-to-end,
  asha-bluetooth incl. the new battery tests, asha-gui incl. the new
  refresh test, and the rest of the suites).
* GTK suite under Xvfb (`DISPLAY=:99 cargo test -p asha-gui --features
  gtk`): **all test binaries green**, including the new
  `gtk_window_original_refresh.rs` (the full device lifecycle on real
  widgets: searching → connected → telemetry updated → unavailable →
  removed → reconnected, with slider initial values, label texts and
  drawn-value flags asserted via the widget inspection snapshot) and the
  existing `gtk_window_original_volume.rs` (the write/throttle paths).
* App-level GUI lifecycle under Xvfb:
  * `gui_lifecycle` — 2/2 pass.
  * `gui_reopen_lifecycle` — **each of the 9 tests passes individually**
    (verified per-test). In a *full sequential file run* one to three
    tests flake per run (which ones varies: g/h/i or b/f/i across runs)
    from cross-test interference on the single shared Xvfb display —
    every flake passes when that test runs alone. This file's
    display-gated path was never exercised before this task (without
    `DISPLAY` every test self-skips), so there is no earlier green
    baseline for it; the failures are not caused by the repairs (the
    same tree passes individually). The one *deterministic* failure
    found in it — `f_forced_kill_then_clean_restart` — was a real bug
    and is fixed (see below).
* End-to-end device path (`dual_device_lifecycle`, real app + mock
  BlueZ bus): 2/2 pass — exercised the new `DeviceAdded{rssi, battery}`
  event fields through the live D-Bus path.

## The bug the new verification exposed (and its fix)

`f_forced_kill_then_clean_restart` failed deterministically in a
fully-built tree: after a `SIGKILL`, the next start was refused with
"Another instance is already running". Root cause: the singleton lock
descriptor was duplicated with `dup(2)` — which clears `FD_CLOEXEC` —
so the ASHA sink child inherited it and kept the `flock` alive after the
parent died. Fixed with `F_DUPFD_CLOEXEC` in
`asha-core/src/lock.rs :: open_and_lock`; the test now passes and no
orphaned child can hold the lock. (The investigation also caught a
false-negative in my own comparison harness: the baseline tree only
"passed" that test because its sink binary had not been built, so no
child ever spawned — the fix is validated against a fully-built tree.)

## Warnings

* The config warnings the app itself prints on startup with the legacy
  key names (`APP.PRIMARY_DEVICES` → canonical spelling) are the
  documented, expected deprecation notices, unchanged by this task.
* Known flake, not introduced by this task: full-file runs of
  `gui_reopen_lifecycle` under a display (see above). Recommended
  follow-up: per-test display isolation or a WM for the Xvfb used by
  that file.

## Remaining limitations (honest list)

1. **No physical audio hardware** (`/dev/snd` absent): no ALSA nodes,
   no ACP device routes, no hardware mixers could exist in any live
   graph here. Every claim about hardware mixer behaviour in
   `GNOME_VOLUME_INVESTIGATION.md` is marked as unverified, with the
   exact on-target verification commands.
2. **No GNOME session** and no `pipewire-pulse` *binary* in the sandbox
   sysroot: the GNOME path was verified by loading the pulse protocol
   module into the daemon and driving it with a real `pactl` client —
   the same protocol and the same sink-volume operation GNOME's slider
   performs — not by moving GNOME's actual slider.
3. **No physical Bluetooth hardware**: the device paths (RSSI, battery,
   alias, reconnect) are covered by the mock-BlueZ end-to-end tests and
   widget-level GTK tests; real-aid behaviour (e.g. a device that never
   exposes `Battery1`) shows the explicit `—` unavailable state by
   construction.
4. The Output slider's runtime volume is not persisted across
   application restarts (only `AUDIO.OUTPUT_VOLUME_DEFAULT` seeds it) —
   a pre-existing documented gap, deliberately not changed (constraint:
   no silent default changes).
5. Orphaned `asha-sink-app` processes can outlive a `SIGKILL`ed parent
   (pre-existing; they no longer hold the lock after the fix). The
   graceful shutdown path reaps them normally.

## Hardware tests performed

* None could be performed — the sandbox exposes no Bluetooth adapters
  and no sound devices. Substituted, clearly labelled: live PipeWire
  graph runs (real daemon, real protocol client) and mock-BlueZ
  end-to-end runs.

## Hardware tests not performed (require the target machine)

* GNOME slider → physical ALSA mixer value (`pactl set-sink-volume` +
  `amixer cget` before/after).
* Route `channelVolumes` hardware flag on a real device route
  (`pw-dump` route params).
* Real hearing-aid pairing/streaming with the repaired GUI (device
  name, RSSI, battery, reconnect fields against a real aid).
* The `hardware` volume mode against a target with a genuine hardware
  route (the Props readback verification is exercised in tests with a
  scripted backend, not against a physical mixer).
