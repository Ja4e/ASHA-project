# Development guide

How to work on asha_manager as a contributor: layout, workflow,
validators, and release steps. Also read
[CONTRIBUTING.md](../CONTRIBUTING.md) for the project conventions.

## Getting a build

See [BUILDING.md](BUILDING.md). Short form:

```bash
cd asha-rust
cargo build --release
cargo test --workspace
```

## Where things live

- Application decisions (connect, reconnect, removal, cooldown,
  pacing): `asha-rust/crates/asha-app/src/coordinator.rs` — pure,
  dependency-injected, unit-tested without a bus.
- Application main loop and wiring: `asha-rust/crates/asha-app/src/app.rs`.
- Settings: the generated registry
  `asha-rust/crates/asha-config/src/registry.json` is the source of
  truth. `asha-rust/scripts/extract_registry.py` regenerates/verifies
  it.
- BlueZ subsystem: `asha-rust/crates/asha-bluetooth/src/`
  (`monitor.rs`, `manager.rs`, `gatt.rs`, `pairing.rs`,
  `reconnect.rs`, `resolver.rs`).
- Audio: `asha-rust/crates/asha-audio/src/combiner.rs` (the pactl
  state machine), the packet-loss policy; the sink in
  `asha-sink`/`asha-sink-app`.
- Tests: unit tests inline (`#[cfg(test)]`); integration tests in each
  crate's `tests/`; the mock BlueZ in `asha-mock-bluez`.

## The settings workflow (important)

Every Markdown file is validated against the registry. If you add,
remove, or change a setting:

1. edit `registry.json` (or the generator input) and regenerate;
2. regenerate `config.example.json`:
   `python -B tools/example_config.py --write`;
3. update the wiki section page for the affected section;
4. run all validators (below) and the test suite.

## Validators (run before every commit)

```bash
python -B tools/doc_check.py --quick      # fast consistency pass
python -B tools/doc_check.py              # full: registry, paths, claims, links
python -B tools/example_config.py --check
python -B asha-rust/scripts/extract_registry.py --verify
cd asha-rust && cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings
cd asha-rust && cargo test --workspace
```

## Code conventions

- `cargo fmt` formatting is mandatory (CI enforces it).
- Comments should explain *why*: protocol requirements, lock ordering,
  concurrency invariants, BlueZ/ASHA semantics, non-obvious
  configuration meaning. The codebase deliberately documents
  cross-thread ownership and lock order at the sites that need it.
- Behaviour changes need tests. The coordinator's decision core has
  high unit coverage; keep it that way — new decisions belong in the
  coordinator with injected dependencies, not in the loop.
- Byte-exact tests (G.722, ASHA payloads, volume bytes) exist to pin
  protocol behaviour; never change an expected byte to make a test
  pass without understanding why the reference produced that byte.
- Rust public API docs: public modules and important public types
  carry doc comments; keep them current when behaviour changes.

## Test environment notes

- GUI tests need Xvfb (`xvfb-run -a cargo test -p asha-app --test
  gui_reopen_lifecycle`).
- Process-level lifecycle tests spawn `asha-manager` + the standalone
  `mock_bluez`; they serialize on an internal lock.
- Known flake: see [TESTING.md](TESTING.md) (the `pactl`-on-PATH
  interaction) before blaming your change.

## Release / archive procedure

Compiled packages and generated files live under `dist/` locally, are
ignored by git, and are never committed or included in the source
archive. Use the release helper to validate, build and publish a
version:

```bash
# Build/validate locally (artifacts go to a temporary directory):
python3 -B tools/release.py --version 0.0.1 --notes-file release-notes.md

# Or only build/check the artifacts without contacting GitHub:
python3 -B tools/release.py --build-only --skip-tests --artifacts-dir /tmp/asha-release-0.0.1
```

The helper checks the working tree/remote push state, runs the docs and
registry gates plus the required-mode workspace tests (pass
`--skip-tests` only when a separate run is already recorded), builds the
locked release binaries, compiles the PO catalogs into a temporary
artifact directory, builds the `.deb`, portable `AppDir` tarball, AppImage, RPM, Flatpak
bundle, Snap, and desktop/AppStream metadata tarball, validates
`ASHA-release.zip`,
and creates/updates the GitHub release with all assets. Authentication
comes from `GITHUB_TOKEN`/`GH_TOKEN` or the stored `github.com` git
credential; `gh` is not required. `--dry-run` stops after building and
prints the upload plan; `--update-existing` replaces same-named assets
on an existing release.

GitHub Actions also builds and attaches the packages automatically:
[`.github/workflows/release.yml`](../.github/workflows/release.yml)
runs on every published release and `v*` tag push (and manually via
`workflow_dispatch` with a tag). Because the repository contains no
compiled outputs, `ASHA-release.zip` stays a small source-only archive.

For an independent reproducibility check, the source archive still has
to build from an empty-target extraction and the recorded suite result
must be updated in [TESTING.md](TESTING.md):

```bash
git archive HEAD -o /tmp/asha-src.zip         # or export a clean tree
# extract into a fresh directory, then:
cd asha-rust && rm -rf target
cargo build --release --locked
cargo test --workspace
sha256sum target/release/asha-manager target/release/asha-sink-app
```

## Commit style

Conventional-ish prefixes (`docs:`, `fix:`, `feat:`, `refactor:`,
`chore:`, `test:`), one logical change per commit, and a body that
says *why*. Big behavioural changes cite the issue they fix.
