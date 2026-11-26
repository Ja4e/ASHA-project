# ASHA protocol notes (as implemented here)

How this implementation uses the ASHA (Audio Streaming for Hearing
Aids) GATT profile. This is a description of **our implementation**,
not a replacement for the ASHA specification.

## Service and characteristics

- **ASHA service UUID**: `0000fdf0-0000-1000-8000-00805f9b34fb`
  (`asha-bluetooth/src/gatt_profile.rs`, registered as the GATT
  profile at startup).
- The characteristic UUIDs used for volume and control are
  **configuration**, not constants: see the `GATT.*` settings in
  [CONFIGURATION.md](CONFIGURATION.md) (and `config.example.json`)
  for the exact keys and defaults your device must match.
- Device discovery/classification is by **advertised name**
  (substring match against the configured device lists), optionally
  constrained by MAC (`APP.PAIR_TRUST_MACS`).

## Audio format

- **G.722**, 16 kHz (`CODEC_G722_16KHZ = 0x02` in the sink's
  AudioStatus; the ACP start command's codec field is
  `ACP_CODEC_G722_16KHZ = 1`) — the fixed ASHA mode this
  implementation supports.
- The sink negotiates **S16P, 2 channels FL/FR, 16000 Hz** with
  PipeWire; each channel is one hearing-aid side.
- The G.722 encoder (`asha-g722`) is **byte-exact** against the
  reference implementation (differential tests); ASHA packet
  construction and the sequence numbering live in `asha-protocol`.

## Volume

- The volume characteristic is written with a single byte
  (`GATT.VOLUME_VALUE`, default `0xff` = maximum in the ASHA scale as
  configured).
- The **volume trigger byte** protocol is byte-exact (unit tests).
- On connect the configured volume is applied; the GUI's manual
  volume writes the same characteristic; `PERSIST.VOLUMES_ENABLED`
  remembers per-device values.
- A timed-out volume write is **not retried** (unknown outcome).

## Session control

- The Audio Control Point start/stop semantics (including the
  side/other-side coordination for binaural) are implemented in the
  sink (`asha-sink/src/side.rs`, `asha-protocol/src/request.rs`).
- The **forwarding gate** holds audio across ASHA stream recovery —
  see [forwarding_hold.md](forwarding_hold.md).
- Read-only-properties handling and the ready/resume flow follow the
  profile's state machine as exercised by the byte-level tests.

## Where the byte-exact tests live

| Concern | Tests |
| --- | --- |
| G.722 encoding | `asha-g722` (differential, byte-exact) |
| ASHA packet layout | `asha-protocol` |
| Volume trigger bytes | `asha-protocol` / `asha-app` |

## Not verified

Protocol correctness at the byte level is verified against the
recorded reference. **Interaction with real hearing-aid firmware is
not verified** — no device has ever been streamed to by this code
(see [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md)).
