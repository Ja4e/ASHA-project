# Changelog

Notable user-visible changes. The engineering history (the Python→Rust
migration record and the per-phase reports) lives in the git history;
this file records what changed from a user's perspective.

## Earlier

The application was ported from Python to Rust (manager, Bluetooth,
audio policy, GUI, sink); the G.722 codec is byte-exact against the
reference. See [HARDWARE_SUPPORT.md](docs/HARDWARE_SUPPORT.md) for the
hardware verification status — no over-the-air verification has been
recorded.
