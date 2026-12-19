# ASHA Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**52 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

External sink process options; no global timeout policy is invented.

### `ASHA.STARTUP_DELAY`

Seconds of fallback settling after spawning the sink when no startup-ready marker is configured; the child is then checked once for exit. Not proof the remote GATT service is ready. Captured by AshaProcessManager; session restart.

**Default:**

```json
0.5
```

**Values / validation:** finite seconds; minimum 0; maximum platform threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.STARTUP.STARTUP_DELAY` (CLI `--asha-sink-startup-startup-delay`, ENV `ASHA_ASHA_SINK_STARTUP_STARTUP_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-startup-delay`
- **Environment:** `ASHA_ASHA_STARTUP_DELAY`

### `ASHA.STARTUP_READY_MARKER`

Literal, case-sensitive child-output substring to wait for during startup, matched across read boundaries; empty string uses STARTUP_DELAY instead. Choose an actual message from the configured sink executable.

**Default:**

```json
""
```

**Values / validation:** string.

- **Canonical name:** `ASHA.SINK.STARTUP.STARTUP_READY_MARKER` (CLI `--asha-sink-startup-startup-ready-marker`, ENV `ASHA_ASHA_SINK_STARTUP_STARTUP_READY_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-startup-ready-marker`
- **Environment:** `ASHA_ASHA_STARTUP_READY_MARKER`

### `ASHA.STARTUP_READY_TIMEOUT`

Seconds to wait for a nonempty STARTUP_READY_MARKER. Existing code warns and proceeds if the marker is not observed by this timeout; this is not confirmed readiness or a strict startup-failure deadline. Nonpositive values warn and proceed without reading. Select slices are not clipped, so the wait can exceed this by up to one ASHA.SELECT_TIMEOUT slice. Running monitor TIMEOUT_QS is separate.

**Default:**

```json
10.0
```

**Values / validation:** finite seconds.

- **Canonical name:** `ASHA.SINK.STARTUP.STARTUP_READY_TIMEOUT` (CLI `--asha-sink-startup-startup-ready-timeout`, ENV `ASHA_ASHA_SINK_STARTUP_STARTUP_READY_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-startup-ready-timeout`
- **Environment:** `ASHA_ASHA_STARTUP_READY_TIMEOUT`

### `ASHA.TERMINATE_GRACE`

**User-deferred semantics:** remains stored-only. Preserve the existing termination algorithm; no alias to active cleanup budgets or polling controls has been introduced.

RESERVED/STORED ONLY: Loaded into process settings but no current termination operation consumes this generic grace value. SHUTDOWN_GRACE_TIMEOUT and TERMINATE_WAIT_TIMEOUT are the active distinct budgets.

**Default:**

```json
1.0
```

**Values / validation:** number.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.TERMINATE_GRACE` (CLI `--asha-sink-lifecycle-terminate-grace`, ENV `ASHA_ASHA_SINK_LIFECYCLE_TERMINATE_GRACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-terminate-grace`
- **Environment:** `ASHA_ASHA_TERMINATE_GRACE`

### `ASHA.TERMINATE_POLL`

**User-deferred semantics:** remains stored-only. Preserve the existing termination algorithm; no alias to active cleanup budgets or polling controls has been introduced.

RESERVED/STORED ONLY: No current termination poll consumes this value. KILL_POLL_INTERVAL is a separate active process-cleanup setting.

**Default:**

```json
0.1
```

**Values / validation:** number.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.TERMINATE_POLL` (CLI `--asha-sink-lifecycle-terminate-poll`, ENV `ASHA_ASHA_SINK_LIFECYCLE_TERMINATE_POLL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-terminate-poll`
- **Environment:** `ASHA_ASHA_TERMINATE_POLL`

### `ASHA.SELECT_TIMEOUT`

Seconds per select slice while waiting for the startup-ready marker on the startup output (PTY or pipe per ASHA.USE_PTY); not the running output monitor's APP.ASHA_MONITOR_SELECT_TIMEOUT.

**Default:**

```json
0.1
```

**Values / validation:** finite seconds; minimum 0; maximum platform threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.STARTUP.SELECT_TIMEOUT` (CLI `--asha-sink-startup-select-timeout`, ENV `ASHA_ASHA_SINK_STARTUP_SELECT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-select-timeout`
- **Environment:** `ASHA_ASHA_SELECT_TIMEOUT`

### `ASHA.READ_BUF_SIZE`

Bytes per startup marker-wait os.read (PTY or pipe); positive integer up to platform sys.maxsize. Use plain integer/decimal-integer text for exact boundary handling; fractional/scientific coercion and generic session overlays can lose precision. Running monitor uses its own APP.ASHA_MONITOR_READ_BUF_SIZE.

**Default:**

```json
1024
```

**Values / validation:** integer; minimum 1; maximum platform sys.maxsize.

- **Canonical name:** `ASHA.SINK.STARTUP.READ_BUF_SIZE` (CLI `--asha-sink-startup-read-buf-size`, ENV `ASHA_ASHA_SINK_STARTUP_READ_BUF_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-read-buf-size`
- **Environment:** `ASHA_ASHA_READ_BUF_SIZE`

### `ASHA.ARGS`

Base argv tokens passed to the external sink. Defaults request threaded buffering, 2M PHY and sink-specific timeout 200; option meanings/units belong to that executable, not Python's operation timeouts.

**Default:**

```json
[
 "--buffer_algorithm",
 "threaded",
 "--phy2m",
 "--timeout",
 "200"
]
```

**Values / validation:** list of NUL-free argv strings; text sources take a JSON array or comma list.

- **Canonical name:** `ASHA.SINK.ARGS.ARGS` (CLI `--asha-sink-args-args`, ENV `ASHA_ASHA_SINK_ARGS_ARGS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-args`
- **Environment:** `ASHA_ASHA_ARGS`

### `ASHA.EXTRA_ARGS`

Additional argv tokens appended after ARGS; empty list adds none. Validate against the installed sink's supported command-line interface.

**Default:**

```json
[]
```

**Values / validation:** list of NUL-free argv strings.

- **Canonical name:** `ASHA.SINK.ARGS.EXTRA_ARGS` (CLI `--asha-sink-args-extra-args`, ENV `ASHA_ASHA_SINK_ARGS_EXTRA_ARGS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-extra-args`
- **Environment:** `ASHA_ASHA_EXTRA_ARGS`

### `ASHA.SINK_VOLUME`

Stream volume passed to the launched sink as the two separate subprocess arguments ["--volume", "<value>"] (never a shell string). The documented sink CLI range is -128..0 with help text "Stream volume from -128 to 0 [Default: -64]"; the registered default -64 therefore reproduces the sink's own default byte exactly. Encoding verified against the actual sink source (asha_pipewire_sink, asha/Config.cxx and asha/Side.cxx, master 9ced203): The CLI value is parsed with ReadInt(-128, 0) into int8_t s_left_volume/s_right_volume (default -64) and written to the ASHA Volume characteristic as m_char.volume.Command({(uint8_t)m_volume}) -- ordinary signed 8-bit two's complement, i.e. Unsigned_byte = signed_volume & 0xFF: -128 -> 0x80, -100 -> 0x9C, -64 -> 0xC0, -60 -> 0xC4, -1 -> 0xFF, 0 -> 0x00 (the --volume argument rejects values > 0; only the sink's runtime stream-volume setter clamps them to 0). The sink's argv loop applies each option occurrence in order and the last --volume wins, so the automatic tokens are emitted BEFORE ASHA.ARGS and ASHA.EXTRA_ARGS: An explicit --volume token there keeps precedence over this setting, preserving existing launch behavior. This argument sets the initial stream volume at sink launch; the manager does not adjust the volume of an already-running sink (the sink itself reacts to system volume changes through PipeWire). It is unrelated to GATT.VOLUME_VALUE, GTK manual writes and ASHA_CONTROL.VOLUME (the Start payload byte). Every launch, restart and relaunch rebuilds the argv through the same profile, so the effective value applies on each subsequent launch. Session restart. This decimal setting is the original spelling of the startup volume. When ASHA.STARTUP_VOLUME_VALUE is set in any source (ENV, CLI, user JSON or hardware profile) that hexadecimal setting decides instead; ASHA.STARTUP_VOLUME_ENABLED=false suppresses the automatic --volume argument altogether (either spelling).

**Default:**

```json
-64
```

**Values / validation:** integer -128..0 (booleans rejected).

- **Canonical name:** `ASHA.VOLUME.SINK.SINK_VOLUME` (CLI `--asha-volume-sink-sink-volume`, ENV `ASHA_ASHA_VOLUME_SINK_SINK_VOLUME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-sink-volume`
- **Environment:** `ASHA_ASHA_SINK_VOLUME`

Runtime layer, (the Rust manager): Every CONFIRMED volume write — the GTK manual GATT write or the coordinator's post-connect write — flows through one choke point (app::volume_sync) that (a) tells the running sink over its stdin command channel (`VOLUME <i8>`, so the sink's ACP-Start byte and post-Start re-assert carry it on every later stream (re)start), (b) replaces the `--volume` argument of every LATER sink spawn in this session, (c) primes the post-connect GATT re-assert (a reconnect never undoes the last choice), and (d) PERSISTS the value as this setting at its canonical path (the latency save's atomic machinery, legacy flat spelling removed in the same write) when `PERSIST.VOLUMES_ENABLED` is on — so the choice survives an application restart, which the original's runtime-only record did not. The session seeds from this setting's configured value (under `ASHA.STARTUP_VOLUME_ENABLED`), which also means the post-connect GATT write re-asserts this value instead of the static `GATT.VOLUME_VALUE` — one source of truth: The legacy code could write 0xff to the aid at connect while the sink stream ran at -64. Re-applying an unchanged value never rewrites the config file.

Runtime layer on top of this setting (2026-10-16): A volume requested through the GTK GATT volume entry feeds the sink on every launch AFTER the request -- the "second session" onward. The requested byte is converted with the exact inverse of the encoding above (0x80 -> -128, 0xC0 -> -64, 0xFF -> -1; a decode above 0 is clamped to 0 by the sink itself) and replaces this setting's value in that launch's argv only; the frozen launch profile is never mutated and the configured value still applies whenever no GUI request exists (including the first launch, and after an application restart since the record is runtime state). The already-running sink is never adjusted. The byte poked by the automatic GATT trigger is the same requested byte, so both automatic paths stay consistent with the GTK request. The conversion rule itself is parameterized by the four registered ASHA.VOLUME_BYTE_* settings below; at their registered defaults it is the historical two's-complement rule exactly.


### `ASHA.STARTUP_VOLUME_ENABLED`

True (the default) launches the sink with the configured startup volume, exactly as before: --volume <value> is added to the sink argv at process creation. False adds no --volume argument from configuration, so the sink starts with its own default (-64, the same byte as the registered default). A volume the user requested through the GTK GATT volume entry still feeds later launches, and an explicit --volume in ASHA.ARGS / ASHA.EXTRA_ARGS still applies; neither is the configured startup volume. Never touches the GATT volume characteristic, per-device volumes, the Start payload byte (ASHA_CONTROL.VOLUME) or the volume of an already-running sink.

PLACEHOLDER

**Default:**

```json
true
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `ASHA.VOLUME.SINK.STARTUP_ENABLED` (CLI `--asha-volume-sink-startup-enabled`, ENV `ASHA_ASHA_VOLUME_SINK_STARTUP_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-startup-volume-enabled`
- **Environment:** `ASHA_ASHA_STARTUP_VOLUME_ENABLED`

### `ASHA.STARTUP_VOLUME_VALUE`

Startup volume as one ASHA volume byte in hexadecimal ('0xC0', '0xc0' or 'C0'; one or two hex digits). The byte is the sink's signed 8-bit two's-complement encoding (0x80 = -128... 0xFF = -1, 0x00 = 0) and is passed to the sink as the DECIMAL integer it decodes to (0xC0 -> '--volume -64'): The sink parses --volume with std::stoi in -128..0, so a hexadecimal token would be misread and a positive value is rejected. Values 0x01..0x7F (positive, outside the sink's range), anything that is not 1-2 hex digits, negative or non-text values are configuration errors; nothing is clamped. The default 0xC0 is the previous behavior (-64, the sink's own default). When this setting is set in any source it takes precedence over ASHA.SINK_VOLUME.

PLACEHOLDER

**Default:**

```json
"0xC0"
```

**Values / validation:** hexadecimal string 0x00 or 0x80..0xFF; session restart required.

- **Canonical name:** `ASHA.VOLUME.SINK.STARTUP_VALUE` (CLI `--asha-volume-sink-startup-value`, ENV `ASHA_ASHA_VOLUME_SINK_STARTUP_VALUE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-startup-volume-value`
- **Environment:** `ASHA_ASHA_STARTUP_VOLUME_VALUE`

### `ASHA.VOLUME_BYTE_BASE`

Numeric base used to decode one requested ASHA volume byte string (the byte a user requests through the GTK GATT volume entry, recorded by RequestedVolumeState) into the signed --volume value fed to the launched sink on the second session onward. The registered default 16 decodes the manual-GATT hex grammar exactly (core.requested_volume hex_to_volume: Int(hex_str, 16)); the canonical recorded spelling is produced with ASHA.VOLUME_BYTE_FORMAT and the decode itself is parameterized by ASHA.VOLUME_BYTE_SIGN_BOUNDARY and ASHA.VOLUME_BYTE_MODULUS. A value the configured base cannot decode is never fatal: The holder keeps the configured launch value and logs the skipped override. Session restart.

**Default:**

```json
16
```

**Values / validation:** integer 2..36 (Python int base domain; booleans rejected).

- **Canonical name:** `ASHA.VOLUME.ENCODING.VOLUME_BYTE_BASE` (CLI `--asha-volume-encoding-volume-byte-base`, ENV `ASHA_ASHA_VOLUME_ENCODING_VOLUME_BYTE_BASE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-volume-byte-base`
- **Environment:** `ASHA_ASHA_VOLUME_BYTE_BASE`

### `ASHA.VOLUME_BYTE_SIGN_BOUNDARY`

Sign boundary of the requested-volume byte decode: Recorded byte values >= this boundary are decoded negative by subtracting ASHA.VOLUME_BYTE_MODULUS (the signed 8-bit two's-complement rule: Default 128 means bytes 0x80..0xFF decode to -128..-1, 0x00..0x7F to 0..127, exactly matching the sink encoding unsigned_byte = signed_volume & 0xFF). Boundary 256 never subtracts and decodes the byte unsigned. Session restart.

**Default:**

```json
128
```

**Values / validation:** integer 0..65536 (<= VOLUME_BYTE_MODULUS; booleans rejected).

- **Canonical name:** `ASHA.VOLUME.ENCODING.VOLUME_BYTE_SIGN_BOUNDARY` (CLI `--asha-volume-encoding-volume-byte-sign-boundary`, ENV `ASHA_ASHA_VOLUME_ENCODING_VOLUME_BYTE_SIGN_BOUNDARY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-volume-byte-sign-boundary`
- **Environment:** `ASHA_ASHA_VOLUME_BYTE_SIGN_BOUNDARY`

### `ASHA.VOLUME_BYTE_MODULUS`

Two's-complement modulus of the requested-volume byte decode: The value subtracted from byte values at or above ASHA.VOLUME_BYTE_SIGN_BOUNDARY (default 256 turns 0x80..0xFF into -128..-1, the exact inverse of the sink's unsigned_byte = signed_volume & 0xFF encoding; see defaults for ASHA.SINK_VOLUME). Session restart.

**Default:**

```json
256
```

**Values / validation:** integer 2..65536 (booleans rejected).

- **Canonical name:** `ASHA.VOLUME.ENCODING.VOLUME_BYTE_MODULUS` (CLI `--asha-volume-encoding-volume-byte-modulus`, ENV `ASHA_ASHA_VOLUME_ENCODING_VOLUME_BYTE_MODULUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-volume-byte-modulus`
- **Environment:** `ASHA_ASHA_VOLUME_BYTE_MODULUS`

### `ASHA.VOLUME_BYTE_FORMAT`

Canonical spelling of one requested ASHA volume byte everywhere it surfaces: The GATT one-shot script's volume token, the outcome reports and the sink-launch log all show this one form (default '0x%02X', the historical spelling, e.g. 0xC0). One zero-padded hex directive with an optional 0x/0X prefix; the manual-GATT grammar accepts the produced spelling back. Session restart.

**Default:**

```json
"0x%02X"
```

**Values / validation:** text matching an optional 0x/0X prefix plus one %0N x/X directive (e.g. '0x%02X', '0x%02x', '%02X').

- **Canonical name:** `ASHA.VOLUME.ENCODING.VOLUME_BYTE_FORMAT` (CLI `--asha-volume-encoding-volume-byte-format`, ENV `ASHA_ASHA_VOLUME_ENCODING_VOLUME_BYTE_FORMAT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-volume-byte-format`
- **Environment:** `ASHA_ASHA_VOLUME_BYTE_FORMAT`

### `ASHA.TERMINATE_SIGNAL`

Signal for process termination/escalation, normally SIGTERM; separate from graceful SHUTDOWN_SIGNAL. Used by the manager's terminate and the monitor's shutdown escalation. Resolved once at construction; unknown, empty or numeric names are rejected before effects (they previously fell back silently).

Python signal name for process termination/escalation, normally SIGTERM; separate from graceful SHUTDOWN_SIGNAL. Invalid names fall back in the existing signal resolver.

**Default:**

```json
"SIGTERM"
```

**Values / validation:** case-insensitive signal.Signals name (aliases such as SIGIOT allowed).

- **Canonical name:** `ASHA.SINK.LIFECYCLE.TERMINATE_SIGNAL` (CLI `--asha-sink-lifecycle-terminate-signal`, ENV `ASHA_ASHA_SINK_LIFECYCLE_TERMINATE_SIGNAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-terminate-signal`
- **Environment:** `ASHA_ASHA_TERMINATE_SIGNAL`

### `ASHA.FORCE_KILL_SIGNAL`

Signal used for forced cleanup, normally SIGKILL; also the monitor's final shutdown escalation. Force killing cannot promise final child output or remote Bluetooth cleanup. Validated and resolved like TERMINATE_SIGNAL.

**Default:**

```json
"SIGKILL"
```

**Values / validation:** case-insensitive signal.Signals name.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.FORCE_KILL_SIGNAL` (CLI `--asha-sink-lifecycle-force-kill-signal`, ENV `ASHA_ASHA_SINK_LIFECYCLE_FORCE_KILL_SIGNAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-force-kill-signal`
- **Environment:** `ASHA_ASHA_FORCE_KILL_SIGNAL`

### `ASHA.KILL_SETTLE_DELAY`

Additional replacement-start pause after startup cleanup has observed the old ASHA process gone. Zero disables; not an exit/readiness proof. No old process or refused cleanup means no pause; terminal shutdown is unaffected. Frozen cleanup profile; session reconstruction. Activates historical 1-second default.

**Operational, user-selected replacement-start gap.** Additional
pause after startup cleanup observes the old process gone and before replacement
build-check/launch. Zero disables. No KILL_SETTLE pause when no old process was found,
when cleanup refuses startup, or during terminal shutdown. The existing 1-second
default is newly active; independent of post-spawn STARTUP_DELAY.

Frozen cleanup profile; finite nonnegative seconds <= threading.TIMEOUT_MAX, with
session reconstruction required. Source changes cannot update the retained snapshot.
This synchronous sleep is additional to the disappearance deadline, not a readiness
proof, cancellable wait, or global startup limit. Signals/termination algorithm and
the user-deferred TERMINATE_GRACE/TERMINATE_POLL controls are unchanged.

**Default:**

```json
1.0
```

**Values / validation:** finite nonnegative seconds <= threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.KILL_SETTLE_DELAY` (CLI `--asha-sink-lifecycle-kill-settle-delay`, ENV `ASHA_ASHA_SINK_LIFECYCLE_KILL_SETTLE_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-kill-settle-delay`
- **Environment:** `ASHA_ASHA_KILL_SETTLE_DELAY`

### `ASHA.CRITICAL_RESTART`

True enables device teardown after a critical ASHA output condition; False skips that teardown branch. The current critical handler still kills the failed sink; RESTART_ON_CRITICAL controls restart publication separately.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.CRITICAL_RESTART` (CLI `--asha-sink-lifecycle-critical-restart`, ENV `ASHA_ASHA_SINK_LIFECYCLE_CRITICAL_RESTART`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-critical-restart`
- **Environment:** `ASHA_ASHA_CRITICAL_RESTART`

### `ASHA.RESTART_ON_CRITICAL`

True publishes existing ASHA restart handling for critical/terminal conditions; False suppresses those publications where gated. Not a universal switch preventing all timeout/reconnect actions.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.RESTART_ON_CRITICAL` (CLI `--asha-sink-lifecycle-restart-on-critical`, ENV `ASHA_ASHA_SINK_LIFECYCLE_RESTART_ON_CRITICAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-restart-on-critical`
- **Environment:** `ASHA_ASHA_RESTART_ON_CRITICAL`

### `ASHA.RESTART_SINK_ON_STREAMING_TRANSITION`

True schedules a restart of the managed asha_pipewire_sink process through the existing AshaMonitor restart path (AshaRestart event -> existing lifecycle owner; the Bluetooth connection and the hearing aids are never touched) when the sink's own output reports a PAUSED -> STREAMING transition. The resume right after the FIRST PAUSED report of a sink process never triggers: Every process generation, including each restart replacement, gets that startup transition free, so a replacement's own init/resume reports cannot cause an uncontrolled restart chain. Repeated PAUSED reports do not re-arm anything; STREAMING -> PAUSED, STREAMING -> STREAMING, GATT write outcomes, packet-loss counters and scanner rediscovery never trigger. Duplicate reports while a request is pending or a restart is in progress coalesce into the running restart, and no request can launch a replacement after application shutdown has begun. False (the default) preserves the historical behavior exactly.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.RESTART_SINK_ON_STREAMING_TRANSITION` (CLI `--asha-sink-lifecycle-restart-sink-on-streaming-transition`, ENV `ASHA_ASHA_SINK_LIFECYCLE_RESTART_SINK_ON_STREAMING_TRANSITION`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-restart-sink-on-streaming-transition`
- **Environment:** `ASHA_ASHA_RESTART_SINK_ON_STREAMING_TRANSITION`

### `ASHA.RESTART_SINK_MIN_PAUSE_SECONDS`

Minimum duration (seconds) the reported PAUSED state must have held before a PAUSED -> STREAMING transition schedules the sink restart. The pause interval starts at the FIRST PAUSED report of the interval and ends at the resume, so the measured duration always covers the whole pause; repeated PAUSED reports never re-arm it. The startup resume (the transition right after the first PAUSED report of a sink process) stays exempt: It is consumed as the startup transition regardless of this value. Short pauses below the minimum are stream flapping; restarting over them churns the audio transport (field log 2026-10-15: Sub-second pauses restarted the sink twice in seven seconds). 0.0 restores the historical behavior where every qualifying transition triggers.

**Default:**

```json
30.0
```

**Values / validation:** 0.0.. 3600.0 seconds.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.RESTART_SINK_MIN_PAUSE_SECONDS` (CLI `--asha-sink-lifecycle-restart-sink-min-pause-seconds`, ENV `ASHA_ASHA_SINK_LIFECYCLE_RESTART_SINK_MIN_PAUSE_SECONDS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-restart-sink-min-pause-seconds`
- **Environment:** `ASHA_ASHA_RESTART_SINK_MIN_PAUSE_SECONDS`

### `ASHA.L2CAP_PENDING_BOUND_MS`

The L2CAP candidate-walk pending bound: the upper bound (in milliseconds) the sink waits on a GENUINELY PENDING L2CAP LE CoC connect candidate before moving to the next address candidate. This is a bound for a pending socket only — the walk's connection-state-aware ordering and its free first poll do the real work: an already-connected device's exact (address, type) hit answers in milliseconds (the kernel completes it inside its own HCI-event context), and an immediately rejected candidate (the async SO_ERROR, e.g. ECONNREFUSED) moves on at once with no wait at all. The default 0 keeps the built-in state-aware pacing: 750 ms while the BlueZ device is Connected (a wrong-keyed candidate can never complete there — the aid is not advertising, so the kernel's background scan finds nothing), and 2500 ms while dialing a disconnected device (a genuine LE connect attempt). Raise it only for adapters whose connect attempts land unusually late; the per-candidate cost of a full miss is bounded by this value.

**Default:**

```json
2500
```

**Values / validation:** 100..60000 milliseconds (0 selects the state-aware defaults described above; the registered default is 2500).

- **Canonical name:** `ASHA.SINK.L2CAP.PENDING.BOUND.MS` (CLI `--asha-sink-l2cap-pending-bound-ms`, ENV `ASHA_ASHA_SINK_L2CAP_PENDING_BOUND_MS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-l2cap-pending-bound-ms`
- **Environment:** `ASHA_ASHA_L2CAP_PENDING_BOUND_MS`

**Restart class:** session_restart — the bound is read at the sink's launch (forwarded as the sink argument `l2cap_pending_bound_ms` before ARGS/EXTRA_ARGS), so a change applies at the next sink session.

### `ASHA.SILENCE_HOLD_SECONDS`

The pause hold: On a PipeWire PAUSED the sink does NOT stop the hearing-aid streams for up to this many seconds — the sides keep streaming synthesized silence (the threaded delivery algorithm's dry-ring synthesis paces it itself; the other algorithms get a 20 ms zero-packet ticker), so a resume inside the window needs NO ACP Stop/Start at all — the smoothest possible transition with zero added latency (the resumed stream's real frames simply continue in the same ring; the accumulator resets as always). When the window expires without a resume the normal pause stop runs, exactly like the legacy behavior delayed. This setting pairs with ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS (the manager-side deferred stop): Both default to 30 seconds, so the sink's own immediate stop (which used to fire on every pause and made the manager's window unreachable) no longer churns the transport. 0 restores the legacy immediate-stop behavior. Streaming silence keeps the ISO link up: The aids render silence instead of tearing down and re-syncing, at the cost of their streaming battery draw for the window's duration.

**Default:**

```json
30.0
```

**Values / validation:** 0.0.. 86400.0 seconds.

- **Canonical name:** `ASHA.SINK.SILENCE.HOLD_SECONDS` (CLI `--asha-sink-silence-hold-seconds`, ENV `ASHA_ASHA_SINK_SILENCE_HOLD_SECONDS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-silence-hold-seconds`
- **Environment:** `ASHA_ASHA_SILENCE_HOLD_SECONDS`


** hardening (the field-report fix):** if the stream is stopped out-of-band during the hold (a manager control write with mismatched windows, an aid-side teardown), the sink detects it — the hold's silence being refused for 2 s means the aid stopped consuming — and re-syncs: The device is stopped, the hold marked unhealthy, and the next resume sends a fresh ACP Start instead of assuming the stream survived. The manager side is clamped to match: Its deferred stop waits for `max(ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS, this setting)` and never dispatches under `ASHA.SILENCE_FOREVER`.
### `ASHA.SILENCE_FOREVER`

The forever hold: Never stop the hearing-aid streams on a PipeWire pause — silence flows until the device disconnects or the stream comes down for another reason (the hold ticker exits on either). Overrides ASHA.SILENCE_HOLD_SECONDS's window. Some aid/phone combinations resync poorly after every stop/start cycle; keeping the link permanently up trades the aids' streaming battery draw for perfectly seamless resume transitions.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.SILENCE.FOREVER` (CLI `--asha-sink-silence-forever`, ENV `ASHA_ASHA_SINK_SILENCE_FOREVER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-silence-forever`
- **Environment:** `ASHA_ASHA_SILENCE_FOREVER`

### `ASHA.TIMEOUT_TEARDOWN`

True tears down devices when the ASHA readiness-progress watchdog expires; False skips that device teardown. Timeout still terminates the current failed sink/restarts through existing handling.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.TIMEOUT_TEARDOWN` (CLI `--asha-sink-lifecycle-timeout-teardown`, ENV `ASHA_ASHA_SINK_LIFECYCLE_TIMEOUT_TEARDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-timeout-teardown`
- **Environment:** `ASHA_ASHA_TIMEOUT_TEARDOWN`

### `ASHA.AUTO_BUILD`

True permits clone-or-seed/verify/configure/build when the sink binary is missing (an existing binary is used as is); with ASHA.SINK_SOURCE 'external' it also requires APP.EXPECTED_COMMIT, checked before startup. False (the default) requires a usable prebuilt executable. Uses the APP source/pin settings (external) or the bundled source (internal) and the ASHA_BUILD tool commands.

**Default:**

```json
false
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.AUTO_BUILD` (CLI `--asha-sink-source-auto-build`, ENV `ASHA_ASHA_SINK_SOURCE_AUTO_BUILD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-auto-build`
- **Environment:** `ASHA_ASHA_AUTO_BUILD`

### `ASHA.SINK_SOURCE`

Which copy of the asha_pipewire_sink source the manager locates, builds and launches. 'external' (the default) is the outside repository: APP.CLONE_DIR is cloned from APP.REPO_URL when ASHA.AUTO_BUILD needs it, exactly as before. 'internal' is the copy of the sink bundled with this application (ASHA_BUILD.SOURCE_DIR, the customized sink that carries the forwarding gate and the STREAM/RESTART control commands used by FORWARDING_HOLD): It is copied into ASHA_BUILD.INTERNAL_DIR and built there, never cloned from the network. Switching the value only changes which tree is used; the other tree is left untouched.

Choose between the outside repository and the sink bundled with this application. The default, `external`, keeps the existing clone-through-link flow exactly as it was; `internal` builds the bundled copy (the customized sink with the forwarding gate and the STREAM/RESTART commands used by FORWARDING_HOLD) from `native/asha_pipewire_sink`. See docs/vendored_sink_source.md.

**Default:**

```json
"external"
```

**Values / validation:** external / internal; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.SINK_SOURCE` (CLI `--asha-sink-source-sink-source`, ENV `ASHA_ASHA_SINK_SOURCE_SINK_SOURCE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-sink-source`
- **Environment:** `ASHA_ASHA_SINK_SOURCE`

### `ASHA.EXECUTABLE_CANDIDATES`

Sink executable names tried in order, first inside TARGET_DIR (when set) and then on PATH. The registered default is the launcher's built-in order: The native Rust sink first, the C++ fallback binary second, the legacy `asha` name last. Setting a custom list replaces the whole order.

**Default:**

```json
[
 "asha-sink-app",
 "asha_pipewire_sink",
 "asha"
]
```

**Values / validation:** list of NUL-free argv strings; text sources take a JSON array or comma list.

- **Canonical name:** `ASHA.SINK.SOURCE.EXECUTABLE_CANDIDATES` (CLI `--asha-sink-source-executable-candidates`, ENV `ASHA_ASHA_SINK_SOURCE_EXECUTABLE_CANDIDATES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-executable-candidates`
- **Environment:** `ASHA_ASHA_EXECUTABLE_CANDIDATES`

### `ASHA.TARGET_DIR`

Optional directory searched first for the sink executable: Each ASHA.EXECUTABLE_CANDIDATES name in order, then the legacy asha_pipewire_sink name, before the candidates are tried on PATH. Empty string skips the directory stage. Consumed by the sink launcher's executable resolution (asha-app/src/sink.rs).

**Default:**

```json
""
```

**Values / validation:** path string, or empty string to disable the directory stage.

- **Canonical name:** `ASHA.SINK.SOURCE.TARGET_DIR` (CLI `--asha-sink-source-target-dir`, ENV `ASHA_ASHA_SINK_SOURCE_TARGET_DIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-target-dir`
- **Environment:** `ASHA_ASHA_TARGET_DIR`

### `ASHA.AUTO_SETCAP`

True permits the configured setcap action on the sink binary; False skips it. May require privileges; never grant capabilities to untrusted binaries.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.BUILD.AUTO_SETCAP` (CLI `--asha-sink-build-auto-setcap`, ENV `ASHA_ASHA_SINK_BUILD_AUTO_SETCAP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-auto-setcap`
- **Environment:** `ASHA_ASHA_AUTO_SETCAP`

### `ASHA.CMAKE_ARGS`

argv appended to ASHA_BUILD.CMAKE_CMD in the build directory; default '..' configures from its parent checkout. Not a shell command.

**Default:**

```json
[
 ".."
]
```

**Values / validation:** list.

- **Canonical name:** `ASHA.SINK.BUILD.CMAKE_ARGS` (CLI `--asha-sink-build-cmake-args`, ENV `ASHA_ASHA_SINK_BUILD_CMAKE_ARGS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-cmake-args`
- **Environment:** `ASHA_ASHA_CMAKE_ARGS`

### `ASHA.MAKE_ARGS`

argv appended to ASHA_BUILD.MAKE_CMD, e.g. ['-j2']; empty uses tool defaults.

**Default:**

```json
[]
```

**Values / validation:** list.

- **Canonical name:** `ASHA.SINK.BUILD.MAKE_ARGS` (CLI `--asha-sink-build-make-args`, ENV `ASHA_ASHA_SINK_BUILD_MAKE_ARGS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-make-args`
- **Environment:** `ASHA_ASHA_MAKE_ARGS`

### `ASHA.SETCAP_CMD`

argv prefix for capability setup, with executable path appended. Default requests cap_net_raw=ep through sudo; only used when AUTO_SETCAP is true.

**Default:**

```json
[
 "sudo",
 "/usr/sbin/setcap",
 "cap_net_raw=ep"
]
```

**Values / validation:** list.

- **Canonical name:** `ASHA.SINK.BUILD.SETCAP_CMD` (CLI `--asha-sink-build-setcap-cmd`, ENV `ASHA_ASHA_SINK_BUILD_SETCAP_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-setcap-cmd`
- **Environment:** `ASHA_ASHA_SETCAP_CMD`

### `ASHA.WRAPPER_CMD`

argv prefix prepended to sink execution; default stdbuf -oL requests line buffering. Empty list disables wrapper; does not guarantee child flush behavior. Null/empty-string entries are dropped (legacy normalization). A missing wrapper is a startup failure; unlike SCAN.WRAPPER_CMD there is no unwrapped fallback.

**Default:**

```json
[
 "stdbuf",
 "-oL"
]
```

**Values / validation:** list of NUL-free argv strings.

- **Canonical name:** `ASHA.SINK.ARGS.WRAPPER_CMD` (CLI `--asha-sink-args-wrapper-cmd`, ENV `ASHA_ASHA_SINK_ARGS_WRAPPER_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-wrapper-cmd`
- **Environment:** `ASHA_ASHA_WRAPPER_CMD`

### `ASHA.USE_PTY`

True opens a PTY for sink stdin/stdout/stderr; False uses stdout/stderr pipes. A failed PTY launch is a startup failure, not an automatic switch to pipe mode. Child buffering and EOF behavior differ.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.PROCESS.USE_PTY` (CLI `--asha-sink-process-use-pty`, ENV `ASHA_ASHA_SINK_PROCESS_USE_PTY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-use-pty`
- **Environment:** `ASHA_ASHA_USE_PTY`

### `ASHA.USE_PROCESS_GROUP`

True launches an owned new session/process group and signals that group during graceful/forced cleanup. False neither creates a group nor signals one: Cleanup is PID-only. Pre-existing/unowned processes are PID-only. Descendants are included only in group mode. Requires a fresh process manager.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.PROCESS.USE_PROCESS_GROUP` (CLI `--asha-sink-process-use-process-group`, ENV `ASHA_ASHA_SINK_PROCESS_USE_PROCESS_GROUP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-use-process-group`
- **Environment:** `ASHA_ASHA_USE_PROCESS_GROUP`

### `ASHA.CLOSE_FDS`

True closes unrelated descriptors in spawned sink processes; False permits eligible descriptor inheritance. Owned PTY/pipe descriptors still follow subprocess wiring.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.PROCESS.CLOSE_FDS` (CLI `--asha-sink-process-close-fds`, ENV `ASHA_ASHA_SINK_PROCESS_CLOSE_FDS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-close-fds`
- **Environment:** `ASHA_ASHA_CLOSE_FDS`

### `ASHA.KILL_EXISTING_DEADLINE`

Captured seconds for the existing-sink polling phase after its cleanup signal, before a new launch. Sleeps are clipped to remaining time; enumeration/signalling are not bounded by this budget. Zero skips waiting, not checks.

Captured in frozen `AshaCleanupTimingSettings.kill_existing_deadline`. The process manager and
monitor share its timing policy. Session reconstruction is required; partial
restart does not rebuild the manager. No live refresh. See workspace
`CONFIGURATION.md` for phase boundaries and the remaining lifecycle limitations.

**Default:** `10.0`

**Values / validation:** finite number in 0..threading.TIMEOUT_MAX; session reconstruction required.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.KILL_EXISTING_DEADLINE` (CLI `--asha-sink-lifecycle-kill-existing-deadline`, ENV `ASHA_ASHA_SINK_LIFECYCLE_KILL_EXISTING_DEADLINE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-kill-existing-deadline`
- **Environment:** `ASHA_ASHA_KILL_EXISTING_DEADLINE` (default namespace)
- **Validation:** finite seconds up to threading.TIMEOUT_MAX; positive poll spacing, other waits may be zero

### `ASHA.KILL_POLL_INTERVAL`

Captured seconds between existing-process, termination and owned-descendant checks. Deadline-based loops clip each sleep to remaining time.

Captured in frozen `AshaCleanupTimingSettings.kill_poll_interval`. The process manager and
monitor share its timing policy. Session reconstruction is required; partial
restart does not rebuild the manager. No live refresh. See workspace
`CONFIGURATION.md` for phase boundaries and the remaining lifecycle limitations.

**Default:** `0.2`

**Values / validation:** finite positive number <= threading.TIMEOUT_MAX; session reconstruction.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.KILL_POLL_INTERVAL` (CLI `--asha-sink-lifecycle-kill-poll-interval`, ENV `ASHA_ASHA_SINK_LIFECYCLE_KILL_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-kill-poll-interval`
- **Environment:** `ASHA_ASHA_KILL_POLL_INTERVAL` (default namespace)
- **Validation:** finite seconds up to threading.TIMEOUT_MAX; positive poll spacing, other waits may be zero

### `ASHA.KILL_RETRY_COUNT`

Captured maximum existence checks before forced termination escalation. Zero skips polling and escalates immediately after the first signal. Not repeated Bluetooth requests; fractional values are rejected.

Captured in frozen `AshaCleanupTimingSettings.kill_retry_count`. The process manager and
monitor share its timing policy. Session reconstruction is required; partial
restart does not rebuild the manager. No live refresh. See workspace
`CONFIGURATION.md` for phase boundaries and the remaining lifecycle limitations.

**Default:** `10`

**Values / validation:** nonnegative platform-sized integer; session reconstruction required.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.KILL_RETRY_COUNT` (CLI `--asha-sink-lifecycle-kill-retry-count`, ENV `ASHA_ASHA_SINK_LIFECYCLE_KILL_RETRY_COUNT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-kill-retry-count`
- **Environment:** `ASHA_ASHA_KILL_RETRY_COUNT` (default namespace)
- **Validation:** exact nonnegative platform-sized integer

### `ASHA.TERMINATE_WAIT_TIMEOUT`

Captured seconds a duplicate terminate caller waits for the current cleanup owner. Timeout returns without competing cleanup/escalation; it does not prove process exit. Also the monitor's terminate-stage exit-wait budget. Zero makes these waits nonblocking.

Captured in frozen `AshaCleanupTimingSettings.terminate_wait_timeout`. The process manager and
monitor share its timing policy. Session reconstruction is required; partial
restart does not rebuild the manager. No live refresh. See workspace
`CONFIGURATION.md` for phase boundaries and the remaining lifecycle limitations.

**Default:** `3.0`

**Values / validation:** finite number in 0..threading.TIMEOUT_MAX; session reconstruction required.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.TERMINATE_WAIT_TIMEOUT` (CLI `--asha-sink-lifecycle-terminate-wait-timeout`, ENV `ASHA_ASHA_SINK_LIFECYCLE_TERMINATE_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-terminate-wait-timeout`
- **Environment:** `ASHA_ASHA_TERMINATE_WAIT_TIMEOUT` (default namespace)
- **Validation:** finite seconds up to threading.TIMEOUT_MAX; positive poll spacing, other waits may be zero

### `ASHA.POST_SIGKILL_WAIT_TIMEOUT`

Captured seconds for the final child wait/reap, whether polling found it gone or forced escalation was attempted. Zero is nonblocking. Also the monitor's final escalation exit-wait and separate reap budget. A timeout does not prove child/group exit. These are per-phase, not whole-cleanup deadlines.

Captured in frozen `AshaCleanupTimingSettings.post_sigkill_wait_timeout`. The process manager and
monitor share its timing policy. Session reconstruction is required; partial
restart does not rebuild the manager. No live refresh. See workspace
`CONFIGURATION.md` for phase boundaries and the remaining lifecycle limitations.

**Default:** `2.0`

**Values / validation:** finite number in 0..threading.TIMEOUT_MAX; session reconstruction required.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.POST_SIGKILL_WAIT_TIMEOUT` (CLI `--asha-sink-lifecycle-post-sigkill-wait-timeout`, ENV `ASHA_ASHA_SINK_LIFECYCLE_POST_SIGKILL_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-post-sigkill-wait-timeout`
- **Environment:** `ASHA_ASHA_POST_SIGKILL_WAIT_TIMEOUT` (default namespace)
- **Validation:** finite seconds up to threading.TIMEOUT_MAX; positive poll spacing, other waits may be zero

### `ASHA.PERSIST_ON_EXIT`

False (default) requests graceful owned-sink shutdown, bounded drain and termination escalation on terminal application exit. True intentionally leaves the ASHA child running and records detachment while releasing Python-owned resources. Partial restarts are separate. Both modes request reader stop/join, but joins are bounded; neither is a final-state quiescence guarantee. This controls process survival, NOT JSON saving or volume persistence. Captured once by the ASHA monitor; a process manager without a settings carrier also means false.

**Default:**

```json
false
```

**Values / validation:** boolean; session restart required.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.PERSIST_ON_EXIT` (CLI `--asha-sink-lifecycle-persist-on-exit`, ENV `ASHA_ASHA_SINK_LIFECYCLE_PERSIST_ON_EXIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-persist-on-exit`
- **Environment:** `ASHA_ASHA_PERSIST_ON_EXIT`

### `ASHA.DRAIN_SELECT_CAP`

Maximum seconds per select slice while draining final sink output; bounds each wait, not the total drain duration.

**Default:**

```json
0.2
```

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.PROCESS.DRAIN_SELECT_CAP` (CLI `--asha-sink-process-drain-select-cap`, ENV `ASHA_ASHA_SINK_PROCESS_DRAIN_SELECT_CAP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-drain-select-cap`
- **Environment:** `ASHA_ASHA_DRAIN_SELECT_CAP`

### `ASHA.SHUTDOWN_SIGNAL`

First graceful nonpersistent-exit signal, normally SIGINT (handled by the sink). Escalation uses TERMINATE_SIGNAL then FORCE_KILL_SIGNAL. Validated and resolved like TERMINATE_SIGNAL; empty is rejected (it previously meant SIGINT).

**Default:**

```json
"SIGINT"
```

**Values / validation:** case-insensitive signal.Signals name.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.SHUTDOWN_SIGNAL` (CLI `--asha-sink-lifecycle-shutdown-signal`, ENV `ASHA_ASHA_SINK_LIFECYCLE_SHUTDOWN_SIGNAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-shutdown-signal`
- **Environment:** `ASHA_ASHA_SHUTDOWN_SIGNAL`

### `ASHA.SHUTDOWN_GRACE_TIMEOUT`

Seconds to allow the sink to exit after SHUTDOWN_SIGNAL before escalation. Not a global application deadline. Zero checks exit once, then escalates.

**Default:**

```json
5.0
```

**Values / validation:** finite seconds in 0..threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.SHUTDOWN_GRACE_TIMEOUT` (CLI `--asha-sink-lifecycle-shutdown-grace-timeout`, ENV `ASHA_ASHA_SINK_LIFECYCLE_SHUTDOWN_GRACE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-shutdown-grace-timeout`
- **Environment:** `ASHA_ASHA_SHUTDOWN_GRACE_TIMEOUT`

### `ASHA.READER_DRAIN_TIMEOUT`

Total seconds the monitor may consume final child output after graceful shutdown request before stopping that drain, even without EOF.

**Default:**

```json
8.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.PROCESS.READER_DRAIN_TIMEOUT` (CLI `--asha-sink-process-reader-drain-timeout`, ENV `ASHA_ASHA_SINK_PROCESS_READER_DRAIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-reader-drain-timeout`
- **Environment:** `ASHA_ASHA_READER_DRAIN_TIMEOUT`

### `ASHA.TERMINATE_WAIT`

Seconds the terminate phase waits after SIGTERM before force-killing the sink; the default matches the accelerated teardown.

**Default:**

```json
1.5
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `ASHA.SINK.TERMINATE.WAIT` (CLI `--asha-sink-terminate-wait`, ENV `ASHA_ASHA_SINK_TERMINATE_WAIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-terminate-wait`
- **Environment:** `ASHA_ASHA_TERMINATE_WAIT`

### `ASHA.RENDER_DELAY_HOLD`

Render-delay hold policy before the freshly armed stream releases its first audio packet: auto (devices' reported render delay, max across sides), off, or a fixed 0..1000 ms value.

**Default:**

```json
"auto"
```

**Values / validation:** string; values auto, off. Session restart required.

- **Canonical name:** `ASHA.SINK.RENDER.DELAY.HOLD` (CLI `--asha-sink-render-delay-hold`, ENV `ASHA_ASHA_SINK_RENDER_DELAY_HOLD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-render-delay-hold`
- **Environment:** `ASHA_ASHA_RENDER_DELAY_HOLD`

### `ASHA.RUST_SINK_PRESERVE`

Preserve the Rust sink child across an application restart instead of terminating it during teardown (default off).

**Default:**

```json
false
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `ASHA.SINK.RUST_SINK_PRESERVE` (CLI `--asha-sink-rust_sink_preserve`, ENV `ASHA_ASHA_SINK_RUST_SINK_PRESERVE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-rust-sink-preserve`
- **Environment:** `ASHA_ASHA_RUST_SINK_PRESERVE`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


