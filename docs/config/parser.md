# PARSER Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**12 registered settings.** Captured with the four stream regexes and
`APP.PARSER_MAX_BUF_SIZE` in frozen `AshaParserSettings`. Compiled patterns and
encoded delimiter are cached. All require session reconstruction; no hot refresh.

See workspace `CONFIGURATION.md` for validation, direct-construction fallback and
lossy overflow details. Custom child state tokens normalize to internal PAUSED /
STREAMING events; only STREAMING can pass the existing automatic-GATT gate.
Decoder errors are not success proof. No physical operation was used for validation.

### `PARSER.ENCODING`

ASHA output codec. The delimiter is encoded with the same codec; complete frames are decoded once. The startup readiness reader (incrementally, so a split character is reassembled) and the DEBUG raw-output mirror (always with replacement) decode with it too.

**Default:**

```json
"utf-8"
```

**Values / validation:** utf-8, ascii or iso8859-1, including aliases.

- **Canonical name:** `ASHA.SINK.PARSER.ENCODING` (CLI `--asha-sink-parser-encoding`, ENV `ASHA_ASHA_SINK_PARSER_ENCODING`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.encoding`
- **CLI:** `--parser-encoding`
- **Environment:** `ASHA_PARSER_ENCODING` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.LINE_DELIM`

Line separator for ASHA stream parsing, normally newline. Must match the child output framing.

**Default:**

```json
"\n"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.LINE_DELIM` (CLI `--asha-sink-parser-line-delim`, ENV `ASHA_ASHA_SINK_PARSER_LINE_DELIM`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.line_delim`
- **CLI:** `--parser-line-delim`
- **Environment:** `ASHA_PARSER_LINE_DELIM` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.DECODE_ERRORS`

Python codec error policy: 'ignore' drops bad bytes, 'replace' inserts replacement characters, 'strict' raises. Also supported: backslashreplace, surrogateescape, surrogatepass. Arbitrary registered handlers are not supported. Also applies to the startup readiness reader, where strict makes undecodable output fail that start.

**Default:**

```json
"ignore"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.DECODE_ERRORS` (CLI `--asha-sink-parser-decode-errors`, ENV `ASHA_ASHA_SINK_PARSER_DECODE_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.decode_errors`
- **CLI:** `--parser-decode-errors`
- **Environment:** `ASHA_PARSER_DECODE_ERRORS` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.REMOVE_MARKER`

Literal ASHA removal marker used to classify device-removal output and rearm automatic GATT state.

**Default:**

```json
"Removing bluetooth device"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.REMOVE_MARKER` (CLI `--asha-sink-parser-remove-marker`, ENV `ASHA_ASHA_SINK_PARSER_REMOVE_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.remove_marker`
- **CLI:** `--parser-remove-marker`
- **Environment:** `ASHA_PARSER_REMOVE_MARKER` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.RING_MARKER`

Literal marker identifying statistics lines before regex extraction.

**Default:**

```json
"Ring Occupancy:"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.RING_MARKER` (CLI `--asha-sink-parser-ring-marker`, ENV `ASHA_ASHA_SINK_PARSER_RING_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.ring_marker`
- **CLI:** `--parser-ring-marker`
- **Environment:** `ASHA_PARSER_RING_MARKER` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.READY_MARKER`

Literal properties-read completion marker; used by the ASHA output parser, not a D-Bus property name.

**Default:**

```json
"Properties read callback"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.READY_MARKER` (CLI `--asha-sink-parser-ready-marker`, ENV `ASHA_ASHA_SINK_PARSER_READY_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.ready_marker`
- **CLI:** `--parser-ready-marker`
- **Environment:** `ASHA_PARSER_READY_MARKER` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.STATE_MARKER`

Literal state-change marker in sink output; recognized STREAMING transitions may trigger the automatic GATT one-shot.

**Default:**

```json
"on_change_state"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.STATE_MARKER` (CLI `--asha-sink-parser-state-marker`, ENV `ASHA_ASHA_SINK_PARSER_STATE_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.state_marker`
- **CLI:** `--parser-state-marker`
- **Environment:** `ASHA_PARSER_STATE_MARKER` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.PAUSED_MARKER`

Literal child token normalized to the internal PAUSED event. Must not equal/contain STREAMING_MARKER (or vice versa). PAUSED never fires auto GATT.

**Default:**

```json
"PAUSED"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.PAUSED_MARKER` (CLI `--asha-sink-parser-paused-marker`, ENV `ASHA_ASHA_SINK_PARSER_PAUSED_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.paused_marker`
- **CLI:** `--parser-paused-marker`
- **Environment:** `ASHA_PARSER_PAUSED_MARKER` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.STREAMING_MARKER`

Literal child token normalized to the internal STREAMING event used by automatic GATT gating, even when the configured child token differs.

**Default:**

```json
"STREAMING"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.STREAMING_MARKER` (CLI `--asha-sink-parser-streaming-marker`, ENV `ASHA_ASHA_SINK_PARSER_STREAMING_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.streaming_marker`
- **CLI:** `--parser-streaming-marker`
- **Environment:** `ASHA_PARSER_STREAMING_MARKER` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.CONNECTED_FALSE_MARKER`

Literal output token that rearms the state-change GATT one-shot after disconnection; not a substitute for native Device1 readiness.

**Default:**

```json
"Connected: false"
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.CONNECTED_FALSE_MARKER` (CLI `--asha-sink-parser-connected-false-marker`, ENV `ASHA_ASHA_SINK_PARSER_CONNECTED_FALSE_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.connected_false_marker`
- **CLI:** `--parser-connected-false-marker`
- **Environment:** `ASHA_PARSER_CONNECTED_FALSE_MARKER` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.STATE_NEW_PREFIX`

Literal prefix before the NEW state token in single-line state transitions, normally 'new: '. Preserve spacing required by the child protocol.

**Default:**

```json
"new: "
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.PARSER.STATE_NEW_PREFIX` (CLI `--asha-sink-parser-state-new-prefix`, ENV `ASHA_ASHA_SINK_PARSER_STATE_NEW_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `AshaParserSettings.state_new_prefix`
- **CLI:** `--parser-state-new-prefix`
- **Environment:** `ASHA_PARSER_STATE_NEW_PREFIX` (default namespace)
- **Refresh:** session reconstruction

### `PARSER.RAW_MIRROR_DECODE_ERRORS`

Decode error handler of the DEBUG raw-output mirror of the ASHA child ([SINK-OUTPUT] lines, PARSER.ENCODING). Separate from PARSER.DECODE_ERRORS: 'strict' is refused because a diagnostic copy must never stop the reader thread.

**Default:**

```json
"replace"
```

**Values / validation:** one of ignore, replace, backslashreplace, surrogateescape; session restart required.

- **Canonical name:** `ASHA.SINK.PARSER.RAW_MIRROR_DECODE_ERRORS` (CLI `--asha-sink-parser-raw-mirror-decode-errors`, ENV `ASHA_ASHA_SINK_PARSER_RAW_MIRROR_DECODE_ERRORS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--parser-raw-mirror-decode-errors`
- **Environment:** `ASHA_PARSER_RAW_MIRROR_DECODE_ERRORS`


