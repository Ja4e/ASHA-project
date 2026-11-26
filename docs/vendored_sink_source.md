# Choosing the sink source: external (default) or internal

The manager can obtain the `asha_pipewire_sink` binary from two places. Which
one is used is an explicit setting, **`ASHA.SINK_SOURCE`**:

| Value | Meaning | Trees and flow |
| --- | --- | --- |
| `external` (**default**) | The outside repository, cloned through a link | `APP.CLONE_DIR` (`~/asha_pipewire_sink`), cloned from `APP.REPO_URL`, verified against `APP.EXPECTED_COMMIT`. Exactly the behaviour the manager always had. |
| `internal` | The copy bundled with this application | `native/asha_pipewire_sink` is copied into `ASHA_BUILD.INTERNAL_DIR` (`~/.local/share/asha_manager/asha_pipewire_sink`) and built there. Never touches the network. |

The two trees are different directories, so switching the value never
overwrites the other one. Both are located at
`<tree>/ASHA_BUILD.BUILD_SUBDIR/ASHA_BUILD.EXECUTABLE_NAME`, even with
`ASHA.AUTO_BUILD` off, so an already-built binary in the selected tree is used
as is.

Nothing is compiled unless you ask for it: `ASHA.AUTO_BUILD` is `false` by
default for both sources.

## Why an internal source exists

The bundled sink is the customized one: besides the forwarding gate
(`HOLD`/`RELEASE`/`STATE`/`PING`) it carries the stream-control commands
**`STREAM`** and **`RESTART`** that FORWARDING_HOLD uses to restart the ASHA
stream through the sink's own lifecycle and to confirm readiness from the
sink. See [forwarding_hold.md](forwarding_hold.md). The default external clone
(the upstream repository) has no control socket at all, so FORWARDING_HOLD
cannot use it; an external fork that only has the gate supports the gate and
the weaker GATT-based recovery.

## What is bundled

`native/asha_pipewire_sink/` (next to the `asha_manager` package) is a copy of
the sink source without build artifacts and without `.git`, plus:

- `VENDORED_COMMIT`: one line, the full hash of the sink commit the copy was
  taken from (`41d7a2a7707a861a02eb94bc17516bc0a99a5e43`, the commit that
  introduced the runtime forwarding-gate control socket).
- `VENDORED_CHANGES.md`: what this copy adds on top of that commit (the
  `STREAM`/`RESTART` stream control). The manifest names the *base* commit; the
  changes file is the list of differences from it.

## The internal flow (`ASHA.SINK_SOURCE: internal`, `ASHA.AUTO_BUILD: true`)

When the binary `INTERNAL_DIR/BUILD_SUBDIR/EXECUTABLE_NAME` does not exist:

1. **Seed**: `ASHA_BUILD.SOURCE_DIR` (`native/asha_pipewire_sink`, resolved
   against the installation root) is copied into `ASHA_BUILD.INTERNAL_DIR`
   through a temporary sibling directory and moved into place with one rename,
   so the directory never appears half-populated. No git, no network.
2. **Identify**: the manifest inside the bundled source must be readable
   (identity, independent of `APP.VERIFY_COMMIT`). `APP.EXPECTED_COMMIT` is
   **optional** for the internal source: empty means no comparison (the source
   ships with the application); when set and `APP.VERIFY_COMMIT` is on, the
   manifest content must equal it exactly.
3. **Configure and build**: `ASHA_BUILD.CMAKE_CMD` / `MAKE_CMD` run in
   `INTERNAL_DIR/BUILD_SUBDIR` under the build lock. An existing binary is
   always used as is and never rebuilt.
4. **Optional setcap**: `ASHA.AUTO_SETCAP` is unchanged (off by default).

An existing `INTERNAL_DIR` is never re-seeded. After upgrading the application
the binary may therefore come from an older bundle; the manager compares the
two manifests the first time it locates the binary and logs one warning naming
both commits. Remove `INTERNAL_DIR` to rebuild from the bundled source.

## The external flow (`ASHA.SINK_SOURCE: external`, the default)

Unchanged: with `ASHA.AUTO_BUILD` on, a missing binary and a missing
`APP.CLONE_DIR`, the manager clones `APP.REPO_URL`, verifies the checkout with
`ASHA_BUILD.GIT_REV_PARSE_CMD` against `APP.EXPECTED_COMMIT` (required and
nonempty for an external auto-build), then configures and builds. The bundled
directory is not consulted at all.

## Failure policy (internal source)

| Situation | Outcome |
| --- | --- |
| `ASHA_BUILD.SOURCE_DIR` missing on disk (e.g. a wheel installed without `native/`) | Build refused with a clear error. **No** fallback to the network clone: choosing `internal` means not using the outside repository. Use `external`, install with `native/`, or point `SOURCE_DIR` at a copy. |
| Manifest unreadable or missing | Refused. |
| Pin set and manifest differs (`VERIFY_COMMIT` on) | Refused with both commits logged. |
| Copy or rename fails (disk full, target appeared concurrently) | The staging copy is removed and the attempt refused. A stale staging directory from a dead process is cleaned by the next attempt. |
| Invalid `ASHA.SINK_SOURCE`, empty `SOURCE_DIR` / `INTERNAL_DIR` with `internal` | Rejected at startup validation, never ignored. |

A packaging note: `native/` is part of the source distribution (`MANIFEST.in`),
but the wheel contains only the `asha_manager` package. An installation from a
wheel therefore has no bundled source and cannot use `internal` unless
`ASHA_BUILD.SOURCE_DIR` points at a copy.

## Config keys involved

| Key | Default | Purpose |
| --- | --- | --- |
| `ASHA.SINK_SOURCE` | `external` | Which source is used. |
| `ASHA.AUTO_BUILD` | `false` | Produce a missing binary from source. |
| `APP.CLONE_DIR` / `APP.REPO_URL` / `APP.EXPECTED_COMMIT` / `APP.VERIFY_COMMIT` | `~/asha_pipewire_sink` / upstream URL / empty / `true` | The external clone and its pin. |
| `ASHA_BUILD.INTERNAL_DIR` | `~/.local/share/asha_manager/asha_pipewire_sink` | The internal tree (seed target, build, binary). |
| `ASHA_BUILD.SOURCE_DIR` / `SOURCE_COMMIT_FILE` | `native/asha_pipewire_sink` / `VENDORED_COMMIT` | The bundled source and its manifest (internal only). |
| `ASHA_BUILD.BUILD_SUBDIR` / `EXECUTABLE_NAME` | `build` / `asha_pipewire_sink` | Binary location inside the selected tree. |

All of them require a session restart and accept the JSON file, CLI
(`--asha-sink-source`, `--asha-build-internal-dir`, ...) and environment
spellings. See the [ASHA_BUILD wiki page](config/asha_build.md).

Example, using the bundled sink:

```json
{ "ASHA": { "SINK_SOURCE": "internal", "AUTO_BUILD": true } }
```

## Building from source in practice

The sink needs PipeWire 0.3 and bluez development headers
(`libpipewire-0.3-dev`, `libspa-0.2-dev`, `libbluetooth-dev` on Debian-like
systems) plus `cmake`, `make`, `pkg-config` and a C++17 compiler. The GTK helper
GUI is skipped automatically when gtkmm-4.0 is absent. The sink needs a running
BlueZ system bus at start-up (it exits before opening its control socket
otherwise).

## Refreshing the bundled copy

1. In the sink repository, commit the state you want to ship and record its
   full hash (`git rev-parse HEAD`).
2. Replace the tree:
   `rsync -a --delete --exclude='.git' --exclude='build*' --exclude='.vscode' SINK_REPO/ native/asha_pipewire_sink/`
3. Re-apply or re-base the changes listed in
   `native/asha_pipewire_sink/VENDORED_CHANGES.md` (they are small and live in
   `asha/StreamControl.hh`, `asha/Device.*`, `asha/Asha.*`, `asha/ControlServer.*`,
   `pipewire_sink.cxx` and `python/asha_forwarding_control.py`), then update that
   file.
4. Write the manifest: `git -C SINK_REPO rev-parse HEAD > native/asha_pipewire_sink/VENDORED_COMMIT`.
5. Keep the manager's forwarding control (`asha-rust/crates/asha-app`, covered by
   `asha-rust/crates/asha-app/tests/forwarding.rs` and the cross-binary
   `asha-rust/crates/asha-app/tests/sink_process.rs`) equal to the sink's
   `python/asha_forwarding_control.py` apart from its header note.
6. Run the suite and the native unit tests; `test_asha_source_vendoring.py`
   fails on a mismatch between the tree, the manifest and the documented defaults.

The bundled tree keeps the sink repository's own license and README; this
document only describes how the manager consumes it.
