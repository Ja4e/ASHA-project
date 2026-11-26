# Contributing to asha_manager

Thank you for helping. This project manages hearing-aid audio for
real people, so correctness and honesty about verification matter more
than speed of merging.

## Read first

- [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) — layout, workflow,
  validators, release steps.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — how the pieces fit.
- [docs/TESTING.md](docs/TESTING.md) — what is tested how, and the
  known environment-dependent failures (do not misread them as your
  regression).

## The short version

1. Fork, branch, small changes.
2. Build and test:

   ```bash
   cd asha-rust
   cargo fmt --all
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```

3. If you touched anything settings-related, regenerate and revalidate
   the generated artifacts (the registry is the source of truth for
   six other files — the validators catch drift, CI runs them):

   ```bash
   python -B tools/example_config.py --write
   python -B tools/doc_check.py
   ```

4. Open a PR with the checklist filled in. Conventional commit
   prefixes (`fix:`, `feat:`, `docs:`, `test:`, `refactor:`,
   `chore:`).

## Rules of the road

- **Never weaken a test** to make it pass: no removed assertions, no
  silent skips, no timeout increases without a demonstrated cause. If
  a test is wrong, prove it and change it openly.
- **Byte-exact tests are contracts.** The G.722, ASHA-packet and
  volume-byte expectations pin protocol behaviour; if one fails,
  understand the reference before touching anything.
- **Claims need evidence.** Do not add hardware-compatibility or
  "works with device X" statements without a recorded run — use the
  hardware test report issue template instead.
- **Comments explain why** (protocol requirements, lock ordering,
  concurrency invariants), not what. The codebase deliberately
  documents its cross-thread ownership decisions — keep that up.
- **Behaviour changes go through the coordinator** with injected
  dependencies and unit tests, not into the main loop.

## Reporting issues

Use the issue templates. For security issues, see
[SECURITY.md](SECURITY.md) — do not open a public issue for those.

## Licensing

By contributing you agree your contributions are licensed under the
project's [AGPL-3.0-or-later license](LICENSE).
