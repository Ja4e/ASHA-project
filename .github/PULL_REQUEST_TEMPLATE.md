<!-- Thank you! Read CONTRIBUTING.md and docs/DEVELOPMENT.md first. -->

## What and why

<!-- What changes, and why — reference the issue if one exists. -->

## Verification

- [ ] `cargo fmt --all` and `cargo clippy --workspace --all-targets --
      -D warnings` pass (CI enforces both).
- [ ] `cargo test --workspace` run; result compared with
      docs/TESTING.md (the two known environment-sensitive lifecycle
      tests are documented there).
- [ ] Behaviour changes have tests (coordinator-level where possible).
- [ ] **Byte-exact expectations unchanged** — or, if a protocol byte
      genuinely changed, the reference evidence is in the PR.
- [ ] No test weakened, skipped, or timeout-increased without a
      demonstrated cause.

## If settings were touched

- [ ] `asha-rust/crates/asha-config/src/registry.json` regenerated or
      updated deliberately.
- [ ] `python -B tools/example_config.py --write` re-run; the diff is
      intentional.
- [ ] `python -B tools/doc_check.py` passes.
- [ ] docs/CONFIGURATION.md and the affected wiki section page updated.

## Documentation

- [ ] User-visible changes documented (README / docs/ pages as
      needed).
- [ ] No verification claims added without evidence (mock tests do
      not prove hardware compatibility — see
      docs/HARDWARE_SUPPORT.md).
