# Building

How to build the Rust workspace, the binaries it produces, and the
optional C++ fallback sink. The reproducible-build procedure at the
end is the same one used to verify this repository's archives.

## Toolchain

- Rust **stable** toolchain (rustup recommended). The workspace was
  built and tested with the stable channel pinned in
  [`rust-toolchain.toml`](../rust-toolchain.toml).
- `cargo fmt` and `cargo clippy` are part of the normal development
  loop (CI runs both).

## Workspace layout

```
asha-rust/
├── Cargo.toml            the workspace manifest
├── crates/
│   ├── asha-app          asha-manager: lifecycle, coordinator, GUI host, lock, CLI
│   ├── asha-config       the generated settings registry + loader/validator
│   ├── asha-bluetooth    BlueZ D-Bus: discovery, monitor, GATT, pair gate, reconnect
│   ├── asha-audio        the pactl combiner state machine, packet-loss policy
│   ├── asha-sink         the PipeWire sink library (pw-cli style loop, ASHA frames)
│   ├── asha-sink-app     the sink binary (asha-sink-app)
│   ├── asha-g722         the G.722 codec (byte-exact vs the reference)
│   ├── asha-protocol     ASHA frame construction, volume trigger bytes
│   ├── asha-gui          the GTK4 window
│   ├── asha-hardware     hardware profiling helpers
│   ├── asha-core         shared primitives (events, run lock, snapshots)
│   └── asha-mock-bluez   the in-process/standalone mock BlueZ used by tests
├── scripts/              registry extraction, validators, build helpers
└── native/               (repository root) the vendored C++ fallback sink
```

## Required native libraries

pkg-config must find: `gtk4`, `libpipewire-0.3`, `spa-0.2`. bindgen
needs `libclang`. If you build the C++ fallback additionally
`glib-2.0`, `gio-2.0`, `cmake`, and optionally ALSA headers.

## Debug build

```bash
cd asha-rust
cargo build                     # debug: target/debug/asha-manager
```

## Release build

```bash
cargo build --release           # target/release/asha-manager, asha-sink-app
```

The workspace's `default-members` is the production surface: a plain
`cargo build` produces exactly the shipped binaries. The mock BlueZ
test service is built only when asked for:

```bash
cargo build --release -p asha-mock-bluez   # target/release/mock_bluez (tests only)
cargo build --release --workspace          # everything, including test tooling
```

## Binary locations and sink discovery

The manager looks for the sink executable in this order:

1. `ASHA.TARGET_DIR` — a `TARGET_NAME` that is not the legacy default
   `asha_pipewire_sink`, then each `ASHA.EXECUTABLE_CANDIDATES` entry
   (default: `asha-sink-app`, `asha_pipewire_sink`, `asha`), then the
   legacy `TARGET_DIR/asha_pipewire_sink`;
2. the MANAGER'S OWN DIRECTORY (the one-tree build layout: `cargo
   build` puts `asha-manager` and `asha-sink-app` into the same
   `target/<profile>/` — running the manager straight from there needs
   no path configuration), with the same name sequence;
3. the candidate names on `PATH`.

A `TARGET_DIR` that is set but yields nothing (a stale extraction, a
directory that no longer exists) is reported by name at startup and the
search continues with the later steps — the resolution log line names
the step that won.

The environment override for `ASHA.TARGET_DIR` is
`ASHA_ASHA_TARGET_DIR` (the `ASHA.` section doubles the `ASHA_`
prefix); its canonical-spelling equivalent is
`ASHA_ASHA_SINK_SOURCE_TARGET_DIR` (from the canonical key
`ASHA.SINK.SOURCE.TARGET_DIR`) — both are accepted, see
[CLI_REFERENCE.md](CLI_REFERENCE.md#environment-variables).

## C++ fallback sink (optional)

The vendored C++ sink lives in `native/asha_pipewire_sink`:

```bash
cd native/asha_pipewire_sink
mkdir build && cd build
cmake .. && make
# produces asha_pipewire_sink; put it on PATH or set ASHA.TARGET_DIR
```

It is a fallback: the Rust `asha-sink-app` is the primary production
executable. Build whichever sink you want to run ahead of time — the
`ASHA.AUTO_BUILD`, `ASHA.SINK_SOURCE` and `ASHA_BUILD.*` keys are
accepted (legacy Python-manager settings, kept so old configuration
files still load) but have no effect in this Rust manager: nothing is
cloned, copied or built at runtime.

## Environment variables for minimal systems

On minimal containers or user prefixes where the libraries are not in
the default locations, export before building (paths as an example):

```bash
export PKG_CONFIG_PATH=/path/to/lib/x86_64-linux-gnu/pkgconfig
export LIBCLANG_PATH=/path/to/lib
export LD_LIBRARY_PATH=/path/to/lib
# for bindgen to find the pipewire headers:
export BINDGEN_EXTRA_CLANG_ARGS="-I/path/include/pipewire-0.3 -I/path/include/spa-0.2"
# headless GUI tests on minimal X11:
export GSK_RENDERER=cairo GDK_BACKEND=x11
```

These are the same variables this project's verification environment
uses.

## Build troubleshooting

| Symptom | Fix |
| --- | --- |
| `failed to run custom command` / bindgen errors | `LIBCLANG_PATH` not set or `libclang` not installed. |
| `The system library gtk4 could not be found` | GTK4 development package missing; check `pkg-config --modversion gtk4`. |
| `libpipewire-0.3` not found | PipeWire development headers missing or `PKG_CONFIG_PATH` wrong. |
| Runtime `cannot open shared object file` | set `LD_LIBRARY_PATH` to the prefix `lib` dir (same as at build time). |
| GUI tests fail with no display | run under Xvfb (`xvfb-run -a cargo test ...`); see [TESTING.md](TESTING.md). |

## Reproducible build procedure

The procedure used to verify this repository's release archives:

```bash
# from a fresh extraction of the archive:
cd asha-rust
rm -rf target                       # build from an empty target directory
cargo build --release --locked      # release profile, locked dependencies
sha256sum target/release/asha-manager target/release/asha-sink-app
cargo test --workspace              # the full suite
```

`Cargo.lock` is committed, so `--locked` reproduces the dependency
set. The recorded suite result for the current tree is in
[TESTING.md](TESTING.md).

## BlueZ ObjectManager path compatibility

Stock bluetoothd serves `org.freedesktop.DBus.ObjectManager` at the bus
root (`/`), covering the whole `/org/bluez` subtree — not at
`/org/bluez` itself. The manager therefore probes BOTH spellings (root
first, matching the Python manager's `busctl` calls), caches the path
that answers, and re-probes after a BlueZ restart. The
`InterfacesAdded`/`InterfacesRemoved` subscriptions are deliberately
path-unconstrained for the same reason. If a startup log ever reports
`ObjectManager enumeration FAILED`, the daemon in front of you serves
its object manager at neither path — that is the loud, deliberate
diagnostic for what used to be a silent "no devices discovered" state.
