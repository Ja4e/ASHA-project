# PP Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**15 registered settings.** Persistent interactive-child transport, not native
D-Bus or the ASHA sink reader. All require **session reconstruction**; there is no
hot refresh. The frozen profile is validated before launching a child, and the
five timing wrappers are sampled once **per child**. The pool captures immutable
source recipes before resources. Replacement and partial-restart children draw fresh
samples from those same captured recipes, not from live JSON/ENV/session values.
Existing children do not reread edits. Reconstruct the session/pool to apply changes.

Fractional PP buffer/line counts are rejected rather than silently truncated. All 15 registered defaults remain unchanged. Standalone children
retain direct construction-time resolution; injected profiles avoid resolver reads.

See the workspace `CONFIGURATION.md` persistent-child section for the full
compatibility/cleanup contract. Defaults retain UTF-8/replacement/LF output;
stdin is now explicitly UTF-8 rather than locale-dependent. Use an explicitly
compatible codec for a non-UTF-8 child. Input encoding is always strict.

Read line caps are exact; drain thresholds are checked between chunks and may be
crossed by the final chunk. Quiescence, a limit, or no output is not success proof.
Zero per-call read budgets/limits do not fall back to defaults. Read budgets are
not total write/launch/cleanup wall-clock bounds. Failed I/O is not retried, and
cleanup aborts buffered input before closing its wrapper.

LF/CRLF values below are JSON string representations: `"\r\n"` means actual
CRLF after JSON parsing, not literal backslash characters. Bash example:
`--pp-command-terminator=$'\r\n'`.

### `PP.ENCODING`

Text encoding for persistent-child stdin and stdout. Supported canonical codecs are utf-8, ascii and iso8859-1 (their Python aliases work). Default pins both directions to the reader's historical UTF-8 encoding.

**Default:**

```json
"utf-8"
```

**Validation:** utf-8, ascii, iso8859-1 and their Python aliases only.

**Values / validation:** utf-8, ascii or iso8859-1, or a Python alias of one of them.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.ENCODING` (CLI `--runtime-io-subprocess-encoding`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_ENCODING`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.text.encoding`
- **CLI:** `--pp-encoding`
- **Environment:** `ASHA_PP_ENCODING` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.DECODE_ERRORS`

Output decoding policy. Strict output errors invalidate the transport; stdin encoding is always strict.

**Default:**

```json
"replace"
```

**Validation:** one of `"replace"`, `"ignore"`, `"strict"`.

**Values / validation:** replace, ignore or strict.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.DECODE_ERRORS` (CLI `--runtime-io-subprocess-decode-errors`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_DECODE_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.text.decode_errors`
- **CLI:** `--pp-decode-errors`
- **Environment:** `ASHA_PP_DECODE_ERRORS` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.RESPONSE_DELIMITER`

Complete output-line delimiter. Input command framing is independently controlled by COMMAND_TERMINATOR.

**Default:**

```json
"\n"
```

**Validation:** one of `"\n"`, `"\r\n"`.

**Values / validation:** LF or CRLF only.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.RESPONSE_DELIMITER` (CLI `--runtime-io-subprocess-response-delimiter`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_RESPONSE_DELIMITER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.text.response_delimiter`
- **CLI:** `--pp-response-delimiter`
- **Environment:** `ASHA_PP_RESPONSE_DELIMITER` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.COMMAND_TERMINATOR`

Terminator appended once to each command. Select only a framing convention supported by the configured child executable.

**Default:**

```json
"\n"
```

**Validation:** one of `"\n"`, `"\r\n"`.

**Values / validation:** LF or CRLF.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.COMMAND_TERMINATOR` (CLI `--runtime-io-subprocess-command-terminator`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_COMMAND_TERMINATOR`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.text.command_terminator`
- **CLI:** `--pp-command-terminator`
- **Environment:** `ASHA_PP_COMMAND_TERMINATOR` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.DRAIN_TIMEOUT`

Seconds allowed to drain initial/pending interactive-child output. Combined with DRAIN_MAX_LINES; does not confirm command success.

**Default:**

```json
"random:0.3,0.7"
```

**Validation:** minimum 0.01; maximum 10.0; numeric wrappers; all endpoints/choices validated; sampled once.

**Values / validation:** number; minimum 0.01; maximum 10.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.DRAIN_TIMEOUT` (CLI `--runtime-io-subprocess-drain-timeout`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_DRAIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.drain_timeout`
- **CLI:** `--pp-drain-timeout`
- **Environment:** `ASHA_PP_DRAIN_TIMEOUT` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.DRAIN_MAX_LINES`

Stop reading more drain chunks after this many complete lines. Checked between chunks, so the final chunk may cross the threshold; 0 disables draining.

**Default:**

```json
50
```

**Validation:** minimum 0; maximum 9223372036854775807 (platform sys.maxsize for integer buffer/line limits).

**Values / validation:** nonnegative integer, at most sys.maxsize.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.DRAIN_MAX_LINES` (CLI `--runtime-io-subprocess-drain-max-lines`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_DRAIN_MAX_LINES`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.drain_max_lines`
- **CLI:** `--pp-drain-max-lines`
- **Environment:** `ASHA_PP_DRAIN_MAX_LINES` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.READ_TIMEOUT`

Default seconds allowed for an interactive command response unless the caller supplies its own timeout.

**Default:**

```json
"random:4.0,6.0"
```

**Validation:** minimum 0.01; maximum 10.0; numeric wrappers; all endpoints/choices validated; sampled once.

**Values / validation:** number; minimum 0.01; maximum 10.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.READ_TIMEOUT` (CLI `--runtime-io-subprocess-read-timeout`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_READ_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.read_timeout`
- **CLI:** `--pp-read-timeout`
- **Environment:** `ASHA_PP_READ_TIMEOUT` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.MAX_LINES`

Maximum complete lines returned by an interactive response read; 0 disables collection. Extra prefetched text is retained, not returned beyond the cap. Hitting a limit does not establish device success.

**Default:**

```json
200
```

**Validation:** minimum 0; maximum 9223372036854775807 (platform sys.maxsize for integer buffer/line limits).

**Values / validation:** integer, 0..sys.maxsize.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.MAX_LINES` (CLI `--runtime-io-subprocess-max-lines`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_MAX_LINES`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.max_lines`
- **CLI:** `--pp-max-lines`
- **Environment:** `ASHA_PP_MAX_LINES` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.SELECT_TIMEOUT`

Seconds per select() slice while reading/draining persistent subprocess output; affects responsiveness, not the overall response budget.

**Default:**

```json
"random:0.03,0.08"
```

**Validation:** minimum 0.01; maximum 10.0; numeric wrappers; all endpoints/choices validated; sampled once.

**Values / validation:** number; minimum 0.01; maximum 10.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.SELECT_TIMEOUT` (CLI `--runtime-io-subprocess-select-timeout`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_SELECT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.select_timeout`
- **CLI:** `--pp-select-timeout`
- **Environment:** `ASHA_PP_SELECT_TIMEOUT` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.SEND_SLEEP`

Seconds of post-send pacing before reading a requested response marker in send(); 0 removes that sleep. Sends without a wait_for marker and send_quiet housekeeping do not use this pause.

**Default:**

```json
"random:0.05,0.15"
```

**Validation:** minimum 0.0; maximum 10.0; numeric wrappers; all endpoints/choices validated; sampled once.

**Values / validation:** number; minimum 0.0; maximum 10.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.SEND_SLEEP` (CLI `--runtime-io-subprocess-send-sleep`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_SEND_SLEEP`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.send_sleep`
- **CLI:** `--pp-send-sleep`
- **Environment:** `ASHA_PP_SEND_SLEEP` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.TERMINATE_WAIT`

Seconds for each persistent-child wait: after terminate and, on timeout, again after kill. Not a combined shutdown deadline; separate from ASHA.

**Default:**

```json
"random:1.5,3.0"
```

**Validation:** minimum 0.0; maximum 30.0; numeric wrappers; all endpoints/choices validated; sampled once.

**Values / validation:** number; minimum 0.0; maximum 30.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.TERMINATE_WAIT` (CLI `--runtime-io-subprocess-terminate-wait`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_TERMINATE_WAIT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.terminate_wait`
- **CLI:** `--pp-terminate-wait`
- **Environment:** `ASHA_PP_TERMINATE_WAIT` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.BUF_SIZE`

Popen text-stream buffer size: 0 unbuffered request, 1 line buffering, -1 platform default, larger positive values requested buffer size. Pipe behavior still depends on the child.

**Default:**

```json
1
```

**Validation:** minimum -1; maximum 9223372036854775807 (platform sys.maxsize for integer buffer/line limits).

**Values / validation:** integer -1..sys.maxsize (-1 platform default, 0 unbuffered, 1 line buffering).

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.BUF_SIZE` (CLI `--runtime-io-subprocess-buf-size`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_BUF_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.buf_size`
- **CLI:** `--pp-buf-size`
- **Environment:** `ASHA_PP_BUF_SIZE` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.CLOSE_FDS`

True closes unrelated file descriptors in interactive subprocesses; False permits eligible descriptor inheritance. Keep True unless intentionally coordinating fds.

**Default:**

```json
true
```

**Validation:** bool.

**Values / validation:** True / False.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.CLOSE_FDS` (CLI `--runtime-io-subprocess-close-fds`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_CLOSE_FDS`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.close_fds`
- **CLI:** `--pp-close-fds`
- **Environment:** `ASHA_PP_CLOSE_FDS` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.PRE_SEND_DRAIN`

Seconds spent draining pending output before sending an interactive command; separate from initial DRAIN_TIMEOUT. 0 skips this I/O wait.

**Default:**

```json
0.1
```

**Validation:** minimum 0.0.

**Values / validation:** finite nonnegative number; not a random wrapper.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.PRE_SEND_DRAIN` (CLI `--runtime-io-subprocess-pre-send-drain`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_PRE_SEND_DRAIN`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.pre_send_drain`
- **CLI:** `--pp-pre-send-drain`
- **Environment:** `ASHA_PP_PRE_SEND_DRAIN` (default namespace)
- **Refresh:** session reconstruction; no live application

### `PP.READ_BUF_SIZE`

Bytes requested per os.read of interactive child output; use a positive practical size. Not the ASHA reader buffer.

**Default:**

```json
4096
```

**Validation:** minimum 1; maximum 9223372036854775807 (platform sys.maxsize for integer buffer/line limits).

**Values / validation:** integer 1..sys.maxsize.

- **Canonical name:** `RUNTIME.IO.SUBPROCESS.READ_BUF_SIZE` (CLI `--runtime-io-subprocess-read-buf-size`, ENV `ASHA_RUNTIME_IO_SUBPROCESS_READ_BUF_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PersistentProcessSettings.read_buf_size`
- **CLI:** `--pp-read-buf-size`
- **Environment:** `ASHA_PP_READ_BUF_SIZE` (default namespace)
- **Refresh:** session reconstruction; no live application


