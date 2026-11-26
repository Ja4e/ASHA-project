# ASHA_BUILD Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**17 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

External build commands/paths; use trusted sources and tools.

### `ASHA_BUILD.LOCK_TIMEOUT`

Total seconds to acquire the nonblocking build lock.

**Default:**

```json
300.0
```

**Values / validation:** finite seconds >= 0.001; expiry aborts without configure/build or retry.

- **Canonical name:** `ASHA.SINK.BUILD.LOCK_TIMEOUT` (CLI `--asha-sink-build-lock-timeout`, ENV `ASHA_ASHA_SINK_BUILD_LOCK_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-lock-timeout`
- **Environment:** `ASHA_ASHA_BUILD_LOCK_TIMEOUT`

### `ASHA_BUILD.LOCK_POLL_INTERVAL`

Seconds between busy-lock acquisition probes; each sleep is bounded by the remaining LOCK_TIMEOUT budget.

**Default:**

```json
0.1
```

**Values / validation:** finite seconds >= 0.001; session restart required.

- **Canonical name:** `ASHA.SINK.BUILD.LOCK_POLL_INTERVAL` (CLI `--asha-sink-build-lock-poll-interval`, ENV `ASHA_ASHA_SINK_BUILD_LOCK_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-lock-poll-interval`
- **Environment:** `ASHA_ASHA_BUILD_LOCK_POLL_INTERVAL`

### `ASHA_BUILD.CLONE_TIMEOUT`

Seconds for one repository clone; timeout aborts this build without retry.

**Default:**

```json
600.0
```

**Values / validation:** finite seconds >= 0.001; session restart required.

- **Canonical name:** `ASHA.SINK.BUILD.CLONE_TIMEOUT` (CLI `--asha-sink-build-clone-timeout`, ENV `ASHA_ASHA_SINK_BUILD_CLONE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-clone-timeout`
- **Environment:** `ASHA_ASHA_BUILD_CLONE_TIMEOUT`

### `ASHA_BUILD.REVISION_TIMEOUT`

Seconds for the revision verification command; timeout aborts without building.

**Default:**

```json
30.0
```

**Values / validation:** finite seconds >= 0.001; session restart required.

- **Canonical name:** `ASHA.SINK.BUILD.REVISION_TIMEOUT` (CLI `--asha-sink-build-revision-timeout`, ENV `ASHA_ASHA_SINK_BUILD_REVISION_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-revision-timeout`
- **Environment:** `ASHA_ASHA_BUILD_REVISION_TIMEOUT`

### `ASHA_BUILD.CONFIGURE_TIMEOUT`

Seconds for one build configuration command; timeout prevents the build command.

**Default:**

```json
300.0
```

**Values / validation:** finite seconds >= 0.001; session restart required.

- **Canonical name:** `ASHA.SINK.BUILD.CONFIGURE_TIMEOUT` (CLI `--asha-sink-build-configure-timeout`, ENV `ASHA_ASHA_SINK_BUILD_CONFIGURE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-configure-timeout`
- **Environment:** `ASHA_ASHA_BUILD_CONFIGURE_TIMEOUT`

### `ASHA_BUILD.BUILD_TIMEOUT`

Seconds for one build command; timeout aborts without retry or setcap.

**Default:**

```json
1800.0
```

**Values / validation:** finite seconds >= 0.001; session restart required.

- **Canonical name:** `ASHA.SINK.BUILD.BUILD_TIMEOUT` (CLI `--asha-sink-build-build-timeout`, ENV `ASHA_ASHA_SINK_BUILD_BUILD_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-build-timeout`
- **Environment:** `ASHA_ASHA_BUILD_BUILD_TIMEOUT`

### `ASHA_BUILD.EXECUTABLE_NAME`

Filename of the external ASHA sink executable within CLONE_DIR/BUILD_SUBDIR; must match the produced binary and name a file (nonempty final component other than '.'/'..'), checked before startup.

**Default:**

```json
"asha_pipewire_sink"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.EXECUTABLE_NAME` (CLI `--asha-sink-source-executable-name`, ENV `ASHA_ASHA_SINK_SOURCE_EXECUTABLE_NAME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-executable-name`
- **Environment:** `ASHA_ASHA_BUILD_EXECUTABLE_NAME`

### `ASHA_BUILD.BUILD_SUBDIR`

Build-directory name relative to APP.CLONE_DIR. Default 'build'; changing it changes executable/build-lock locations; empty uses CLONE_DIR itself.

**Default:**

```json
"build"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.BUILD_SUBDIR` (CLI `--asha-sink-source-build-subdir`, ENV `ASHA_ASHA_SINK_SOURCE_BUILD_SUBDIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-build-subdir`
- **Environment:** `ASHA_ASHA_BUILD_BUILD_SUBDIR`

### `ASHA_BUILD.BUILD_LOCK_FILE`

Filename for serializing concurrent builds inside the build directory; separate from the running application's process lock. Must name a file when ASHA.AUTO_BUILD is on.

**Default:**

```json
"build.lock"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.BUILD.BUILD_LOCK_FILE` (CLI `--asha-sink-build-build-lock-file`, ENV `ASHA_ASHA_SINK_BUILD_BUILD_LOCK_FILE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-build-lock-file`
- **Environment:** `ASHA_ASHA_BUILD_BUILD_LOCK_FILE`

### `ASHA_BUILD.BUILD_LOCK_PERMS`

Integer permissions for creating the build lock (applied only when the file is created, subject to the umask); 0o600 in Python = 384 in JSON. Keep private to the build owner.

**Default:**

```json
384
```

**Values / validation:** integer; minimum 0; maximum 511; session restart required.

- **Canonical name:** `ASHA.SINK.BUILD.BUILD_LOCK_PERMS` (CLI `--asha-sink-build-build-lock-perms`, ENV `ASHA_ASHA_SINK_BUILD_BUILD_LOCK_PERMS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-build-lock-perms`
- **Environment:** `ASHA_ASHA_BUILD_BUILD_LOCK_PERMS`

### `ASHA_BUILD.SOURCE_DIR`

The sink source bundled with this application, used only when ASHA.SINK_SOURCE is 'internal': when ASHA.AUTO_BUILD is on, the binary is missing and ASHA_BUILD.INTERNAL_DIR does not exist, this tree is copied into INTERNAL_DIR (atomically, via a temporary sibling directory) and built there. The default 'native/asha_pipewire_sink' is resolved relative to the installation root (the parent directory of the installed asha_manager package), not the working directory; '~' expands to home; an absolute path is used as is. It must name an existing directory in 'internal' mode (there is no network fallback for the internal source). Seeding requires a readable manifest (ASHA_BUILD.SOURCE_COMMIT_FILE) regardless of APP.VERIFY_COMMIT (identity, not comparison). Not used when ASHA.SINK_SOURCE is 'external'.

**Default:**

```json
"native/asha_pipewire_sink"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.SOURCE_DIR` (CLI `--asha-sink-source-source-dir`, ENV `ASHA_ASHA_SINK_SOURCE_SOURCE_DIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-source-dir`
- **Environment:** `ASHA_ASHA_BUILD_SOURCE_DIR`

The default value names the copy of the sink source shipped with this application (`native/asha_pipewire_sink` next to the `asha_manager` package, taken from sink commit `41d7a2a7707a861a02eb94bc17516bc0a99a5e43` plus the changes listed in its `VENDORED_CHANGES.md`). It is consulted only with `ASHA.SINK_SOURCE=internal`; relative values resolve against the installation root (the parent directory of the installed `asha_manager` package), not the working directory. An installation from a wheel does not contain `native/`, so `internal` needs this pointed at a copy there. See docs/vendored_sink_source.md.

### `ASHA_BUILD.SOURCE_COMMIT_FILE`

Name of the commit manifest inside ASHA_BUILD.SOURCE_DIR (the full hash of the sink commit the bundled copy was taken from); with ASHA.SINK_SOURCE 'internal', a nonempty APP.EXPECTED_COMMIT must equal its stripped content when APP.VERIFY_COMMIT is on. Must name a file (nonempty final component other than '.'/'..') when ASHA.AUTO_BUILD is on and ASHA.SINK_SOURCE is 'internal'.

**Default:**

```json
"VENDORED_COMMIT"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.SOURCE_COMMIT_FILE` (CLI `--asha-sink-source-source-commit-file`, ENV `ASHA_ASHA_SINK_SOURCE_SOURCE_COMMIT_FILE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-source-commit-file`
- **Environment:** `ASHA_ASHA_BUILD_SOURCE_COMMIT_FILE`

A seeded internal tree keeps its manifest. It is compared with the bundled one once, when the internal binary is located, to warn that the build predates the bundled source; with a nonempty `APP.EXPECTED_COMMIT` and `APP.VERIFY_COMMIT` on it is also compared with the pin before a seed or rebuild.

### `ASHA_BUILD.GIT_CMD`

argv prefix for source checkout acquisition, normally ['git','clone']; repository URL and destination are appended.

**Default:**

```json
[
  "git",
  "clone"
]
```

**Values / validation:** list.

- **Canonical name:** `ASHA.SINK.BUILD.GIT_CMD` (CLI `--asha-sink-build-git-cmd`, ENV `ASHA_ASHA_SINK_BUILD_GIT_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-git-cmd`
- **Environment:** `ASHA_ASHA_BUILD_GIT_CMD`

### `ASHA_BUILD.GIT_REV_PARSE_CMD`

argv used to read checked-out commit identity, normally git rev-parse HEAD; output must be comparable to EXPECTED_COMMIT.

**Default:**

```json
[
  "git",
  "rev-parse",
  "HEAD"
]
```

**Values / validation:** list.

- **Canonical name:** `ASHA.SINK.BUILD.GIT_REV_PARSE_CMD` (CLI `--asha-sink-build-git-rev-parse-cmd`, ENV `ASHA_ASHA_SINK_BUILD_GIT_REV_PARSE_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-git-rev-parse-cmd`
- **Environment:** `ASHA_ASHA_BUILD_GIT_REV_PARSE_CMD`

### `ASHA_BUILD.CMAKE_CMD`

argv prefix for the configure tool; ASHA.CMAKE_ARGS are appended in the build directory.

**Default:**

```json
[
  "cmake"
]
```

**Values / validation:** list.

- **Canonical name:** `ASHA.SINK.BUILD.CMAKE_CMD` (CLI `--asha-sink-build-cmake-cmd`, ENV `ASHA_ASHA_SINK_BUILD_CMAKE_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-cmake-cmd`
- **Environment:** `ASHA_ASHA_BUILD_CMAKE_CMD`

### `ASHA_BUILD.MAKE_CMD`

argv prefix for the build tool; ASHA.MAKE_ARGS are appended. Choose tools compatible with the generated build files.

**Default:**

```json
[
  "make"
]
```

**Values / validation:** list.

- **Canonical name:** `ASHA.SINK.BUILD.MAKE_CMD` (CLI `--asha-sink-build-make-cmd`, ENV `ASHA_ASHA_SINK_BUILD_MAKE_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-make-cmd`
- **Environment:** `ASHA_ASHA_BUILD_MAKE_CMD`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

### `ASHA_BUILD.INTERNAL_DIR`

Local directory of the 'internal' sink source (ASHA.SINK_SOURCE): the bundled source is copied here and built in INTERNAL_DIR/BUILD_SUBDIR, and the binary is INTERNAL_DIR/BUILD_SUBDIR/EXECUTABLE_NAME even with AUTO_BUILD off. A separate tree from APP.CLONE_DIR, so the external checkout and the internal build never overwrite each other; '~' expands to home once at startup; a relative path uses the working directory. Not used when ASHA.SINK_SOURCE is 'external'.

A separate tree from APP.CLONE_DIR: the external checkout and the internal build never overwrite each other. Remove this directory to rebuild after upgrading the application's bundled source.

**Default:**

```json
"~/.local/share/asha_manager/asha_pipewire_sink"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.INTERNAL_DIR` (CLI `--asha-sink-source-internal-dir`, ENV `ASHA_ASHA_SINK_SOURCE_INTERNAL_DIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-build-internal-dir`
- **Environment:** `ASHA_ASHA_BUILD_INTERNAL_DIR`
