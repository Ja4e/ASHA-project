# Verification Report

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
