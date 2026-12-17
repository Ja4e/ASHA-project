# Coverage Report

Measured on 2026-12-18 with Rust 1.100.1 (LLVM 23.1.7), PipeWire
1.6.12, WirePlumber 0.5.21, and the full all-feature workspace test
surface under required-mode environment variables. This is an
instrumented test-suite coverage snapshot, **not** a coverage claim for
physical hardware behavior.

## How it was produced

```bash
cd asha-rust
FEATURES="asha-app/pipewire,asha-audio/pipewire,asha-sink/pipewire"

# Instrumented test binaries (and release binaries for process-level tests)
RUSTFLAGS="-C instrument-coverage" CARGO_INCREMENTAL=0 \
CARGO_TARGET_DIR=/tmp/asha-coverage-target \
cargo test --workspace --locked --features "$FEATURES" --no-run
RUSTFLAGS="-C instrument-coverage" CARGO_INCREMENTAL=0 \
CARGO_TARGET_DIR=/tmp/asha-coverage-target \
cargo build --release --locked -p asha-app -p asha-mock-bluez -p asha-sink-app

# Run everything (GUI + live PipeWire gates required)
RUSTFLAGS="-C instrument-coverage" CARGO_INCREMENTAL=0 \
CARGO_TARGET_DIR=/tmp/asha-coverage-target \
LLVM_PROFILE_FILE="/tmp/coverage-prof/%p-%m.profraw" \
ASHA_REQUIRE_DISPLAY=1 ASHA_REQUIRE_LIVE_PW=1 \
xvfb-run -a cargo test --workspace --locked --features "$FEATURES"

# Merge + report (system llvm-profdata / llvm-cov)
llvm-profdata merge -sparse -o coverage.profdata /tmp/coverage-prof/*.profraw
llvm-cov report --instr-profile=coverage.profdata \
  --include-filename-regex='^.*/asha-rust/crates/' \
  --object <each test/release binary> \
  > coverage-report.txt
```

The coverage run completed **1596 passed, 0 failed, 4 ignored** on the
all-feature workspace surface (the two later test-only regression
additions and the `pw_live_perf` / `pw_live_routes` test-accounting
hardening do not change production source lines covered). The four
ignored tests were the two `pw::tests` mock benchmarks, the
minutes-long `pw_live_soak`, and the `pw_dual_debug` diagnostic; the
soak, benchmarks and diagnostic were also executed separately with
live required mode and passed.

## Summary

| Scope | Regions | Functions | Lines |
| --- | --- | --- | --- |
| All covered files under `asha-rust/crates/` (production source + inline test modules + integration tests) | 85.90% | 81.32% | 85.02% |
| Production source paths under `*/src/` only (217 files; includes inline `#[cfg(test)]` modules) | 83.41% | 80.65% | 82.98% |

The source-only line metric covers **55,388 / 66,751 lines
(82.98%)** and is conservative for pure production code because
`*/src/` includes inline test modules whose lines execute during the
suite. Hardware-dependent and process-boundary paths cannot be
exercised against a physical radio in this environment.

### Per-crate source coverage (`*/src/` lines)

| Crate | Line coverage | Covered / total |
| --- | --- | --- |
| `asha-g722` | 98.2% | 221 / 225 |
| `asha-config` | 91.2% | 1,923 / 2,109 |
| `asha-gui` | 89.8% | 3,773 / 4,202 |
| `asha-audio` | 86.3% | 6,884 / 7,978 |
| `asha-protocol` | 85.9% | 1,282 / 1,492 |
| `asha-core` | 85.7% | 3,024 / 3,528 |
| `asha-mock-bluez` | 85.7% | 1,270 / 1,482 |
| `asha-bluetooth` | 82.9% | 13,426 / 16,195 |
| `asha-sink` | 81.6% | 3,421 / 4,192 |
| `asha-app` | 79.9% | 18,485 / 23,129 |
| `asha-hardware` | 79.7% | 1,305 / 1,637 |
| `asha-sink-app` | 64.3% | 374 / 582 |

### Defect-fix hot spots

The adapter-power/reconnect code paths changed in the 2026-12-18
release-qualification round are covered by deterministic tests:

| File | Source line coverage | Notes |
| --- | --- | --- |
| `asha-bluetooth/src/connect_gate.rs` | 79.7% | wait/reconciliation/error branches; regression tests cover transient Connected++abort, timeout+connected, timeout+dropped-link, InProgress and stale-generation invalidation |
| `asha-bluetooth/src/monitor/run.rs` | 90.0% | includes the BlueZ teardown signal-burst regression |
| `asha-app/src/coordinator.rs` | 75.8% | includes power-cycle re-arm and repeated-cycle decisions; inline coordinator tests are 99.7% covered |
| `asha-app/src/app/coordinator_deps.rs` | 63.2% | manual-pair already-connected pre-check covered; many app-wiring branches remain process/GUI-only |
| `asha-sink/src/pw.rs` | 78.6% | live PipeWire frontend; pause-hold and pipeline paths exercised by live tests |

## Largest remaining gaps (prioritized)

These are the main places where additional tests would have the
highest coverage return:

1. **`asha-app/src/app/setup.rs`** (76.1% covered, 475 missed lines) —
   first-run/setup wizard and CLI provisioning branches.
2. **`asha-app/src/app/gui/original_window.rs`** and
   `asha-gui/src/original/host_original/widgets.rs` — GTK interactive
   drag/dialog edge paths that are hard to drive under Xvfb without a
   window manager.
3. **`asha-bluetooth/src/raw_hci.rs`** (37.4%) — raw HCI command paths
   require controller/hardware privileges or injected syscall faults.
4. **`asha-app/src/app/hw_volume_bridge.rs`** (9.4%) and
   `hardware_wiring.rs` (43.4%) — feature-gated hardware-volume paths
   depend on real PipeWire device routes/mixers.
5. **`asha-app/src/app/subsystem_wiring.rs`** (37.7%) and
   `asha-app/src/app.rs` (56.5%) — application composition root; much
   of this is exercised only through spawned release binaries in
   process tests (and inline `#[cfg(test)]` wiring is not unit-driven).
6. **`asha-sink-app/src/main.rs`** (47.4%) and `asha-sink/src/linux.rs`
   (46.4%) — production binary entry / real kernel socket error paths.
7. **Transport/platform backends** (`asha-audio/src/pw/commands.rs`,
   `asha-bluetooth/src/asha_side/transport.rs`, `asha-sink` live Linux
   socket code) — mostly require live kernel/PipeWire fault injection.

Coverage is intentionally not faked by weakening assertions or
counting skipped tests: required-mode runs turn missing live
PipeWire/display environments into hard failures, and ignored tests
are listed explicitly above.

## Reproduce / gate notes

- The repository's CI does not run instrumented coverage by default
  (the `RUSTFLAGS=-C instrument-coverage` build is significantly slower
  and environment-heavy); run the commands above on a host with Xvfb
  and PipeWire/WirePlumber installed for a fresh snapshot.
- Coverage artifacts (`*.profraw`, `*.profdata`) are ignored by
  `.gitignore` and rejected by the release-archive validator; do not
  ship them.
