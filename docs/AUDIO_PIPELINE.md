# Audio pipeline

How audio flows from the application's perspective, and which parts
are verified how.

## The chain

```
 hearing aid (ASHA GATT notifications)
        ▲
        │  G.722 frames, sequence-numbered ASHA packets
 asha-sink-app (child process, PipeWire client)
        ▲
        │  PipeWire graph: S16P 2ch FL/FR @ 16 kHz
 system audio (PipeWire or PulseAudio)
        ▲
        │  routing backends: pactl modules or native PipeWire
        │  routes (optional combiner)
 per-output latency (LAT1/LAT2)
```

## Components

**The sink (`asha-sink-app`)** — a PipeWire client
(`asha-rust/crates/asha-sink/src/pw.rs`). It negotiates S16P, two
channels (FL/FR), 16000 Hz; each channel is one hearing-aid side. It
G.722-encodes (`asha-g722`, byte-exact vs the reference) and sends
ASHA packets over the GATT notifications. Its **stdout protocol**
(stream events, packet-loss reports, state markers — see
[stream_events_protocol.md](stream_events_protocol.md)) is parsed by
the manager and drives both the GUI state and the packet-loss policy.
The manager owns the process: spawn on connect, restart by the
recovery poll when it dies, grace-then-kill at shutdown.

**The forwarding gate** — when the ASHA stream must recover, the
sink's gate holds audio (no Stop) until readiness returns, then
resumes automatically; see
[forwarding_hold.md](forwarding_hold.md).

**The combiner (optional)** — with `AUDIO.ENABLED`, the routing
backend builds a null-sink + loopback topology combining both aids into
one output, with per-side latency (`AUDIO.LAT1`/`LAT2`). The state
machine (`asha-audio/src/combiner.rs`) models module ids, zombie
scanning and idempotent teardown; its `pactl` calls each carry a
per-command timeout. **The start sequence runs on a background
thread** (the same executor-off-the-event-path shape as the original
Python), so a hung audio server delays audio but does not freeze the
application.

**Packet-loss policy (optional)** — the sink's loss reports step the
latency up/down within `PL_*` bounds (`PL_THRESHOLD`, `PL_STEP`,
`PL_MAX_LATENCY`, spike/drift detection, cooldown), optionally
affecting the sink and triggering reconnect decisions on sustained
loss.

## Latency

Per-side latency values are written to the loopbacks; the GUI offers
Apply/Reset (the one live-applied setting group) and
`PERSIST.LATENCIES_ENABLED` keeps them across sessions.

## Verification status

| Part | Verified by |
| --- | --- |
| G.722 bytes | byte-exact differential tests |
| ASHA packet layout, volume bytes | byte-level tests |
| Sink vs a real PipeWire server | the `pw_live` tests (private PipeWire instance) |
| Combiner topology | scripted pactl runner tests (mock) |
| End-to-end with real hearing aids | **not verified** — no hardware evidence |

## Routing backends

Every audio-server operation the combiner needs goes through one
`RoutingBackend` trait boundary (`asha-audio/src/routing.rs`), so the
topology policy is a single state machine with two interchangeable
implementations:

* **Legacy (`AUDIO.BACKEND=legacy`, the default)** — the same `pactl`
  subprocess commands as always (null sinks, loopbacks, the combined
  sink, volume save/restore, the `list short` listings). Wire-compatible
  with the historical behavior.
* **Native (`native-preferred`/`native-only`)** — an in-process
  PipeWire backend (`asha-audio/src/pw.rs`, cargo feature `pipewire`):
  one `pipewire` context with a registry listener replacing the
  long-lived `pactl subscribe` process, null-sink nodes materialized
  through the adapter factory, and playback routes replacing the pulse
  modules. **Status: the connection, registry/event path and real
  null-sink node creation/unload are LIVE-VERIFIED (a private PipeWire
  1.4.2 + WirePlumber 0.5.8 graph; see `pw_live_registry` in
  asha-audio). The loopback/combined routes and the default-sink /
  volume writes are NOT implemented yet, so audio does not flow to the
  targets through this backend and the legacy backend remains the
  default.** Build with `--features asha-audio/pipewire`
  (asha-app: `pipewire`) to compile it — it needs libpipewire-0.3
  headers (bindgen) at build time.

Selection happens once per session and is logged with its reason. A
failed native initialization falls back to the legacy backend at most
once (`AUDIO.NATIVE_FALLBACK_POLICY=once`, the default) or refuses
(`fail`); per-operation failures are reported, never silently switched.

## Dual-device lifecycle

The combiner starts, stops and reconciles its two routing sides
**concurrently** (`AUDIO.START_CONCURRENT`, default on): one thread per
side, each with its own backend instance, waiting for its own target
(event-driven where the backend provides events), creating its own
null sink and loopback, and recording its own outcome. A side whose
modules fail tears only itself down — the healthy side keeps routing,
and the combined sink covers the ready sides. `AUDIO.START_MIN_SIDES`
(1 = the ASHA side is required, 2 = both) sets how many sides must be
ready for the start to succeed.

Target devices are resolved by identity, not just by transient names
(`AUDIO.TARGET1_MODE`/`TARGET2_MODE`: exact name — the default —,
description, the server default sink, or ASHA-aware auto discovery of
`asha_*` nodes). A resolved target that vanishes (or a restarted audio
server) is invalidated and re-resolved; a live resolution is never
silently redirected to a different sink.

Channel-to-output routing is configurable
(`AUDIO.ROUTING_MODE=legacy|combined|separate`): `separate` routes the
left channel to routing target A and the right channel to target B
through the existing channel-map mechanism. This layer routes PCM
audio only — the G.722 codec belongs to the ASHA transmission path in
the sink application and stays independent of output routing.

## Left/right devices

One binaural pair is one sink "device" keyed by its `hi_sync_id`, with
one side per ear (the ASHA capability bit). The sink application owns
the pairing, the per-side G.722 encoding and the stereo channel split;
the manager reads each aid's side and pair id from the ASHA
Read-Only-Properties characteristic when it connects, tracks
per-device lifecycle records (requested state, acknowledgement,
streaming state, generation-guarded transitions, recovery), and the
GUI can present fixed left/right device widgets (see the
[configuration wiki](config/gtk.md) for `GTK.DESIGN`).


## The native dual-output backend (feature `pipewire`)

`AUDIO.BACKEND=native-preferred` selects the in-process backend
(`asha-audio/src/pw.rs`): one PipeWire context on a dedicated loop
thread, a registry listener replacing `pactl subscribe`, and a fully
server-acknowledged topology — null sinks, branch routes
(`pw_branch.rs`: capture from the side null-sink's monitor + playback
into the target, per-branch CLOSED gates, SPSC ring), the combined
virtual sink with `link-factory` links into the slaves, the default-
sink metadata, and Props volume writes verified by parsed readback.
Every acknowledgement is a graph observation after a `pw_core_sync`
round trip; subscriber proxies are kept alive (events die with the
proxy).

The strict dual-output barrier (`AUDIO.DUAL_BARRIER=strict`, the
default for native sessions) makes
`FORWARDING = READY_A && READY_B && !HOLD_A && !HOLD_B &&
GLOBAL_RELEASED` an enforced predicate: the branch gates default
closed, the engine's Phase H closes them before any per-device
messaging, and the release choke point verifies every branch before
anything opens. `independent` (per-branch flow control only) and
`off` (legacy semantics) are documented, loud, deliberate weakenings.

The physical-output volume (`AUDIO.OUTPUT_VOLUME_MODE=auto`): the
probe (a delta-then-restore write plus the device route's hardware
flag) decides — identical verified hardware volume on both targets,
or the identical branch software gain; never mixed. The GATT stream
and microphone volumes are separate domains and unchanged.

## Operation support matrix (native vs legacy, verified 2026-11-27)

| Operation | legacy (pactl) | native (pipewire-rs) | Notes |
| --- | --- | --- | --- |
| List sinks / describe sinks | `pactl list short sinks` | registry snapshot | both carry descriptions |
| Sink events (add/remove) | `pactl subscribe` | registry listener | native also tracks ports/links/devices/metadata |
| Server restart marker | subscriber exit | core `error` (EPIPE on the core id) | both feed the same `on_audio_server_restarted` |
| Create null sink | `module-null-sink` | adapter factory node | native: registry-confirmed before `Ok` |
| Create loopback | `module-loopback` | in-process branch (capture+playback streams, ring, gate) | native adds the CLOSED-by-default branch gate |
| Create combined | `module-combine-sink` | combined node + `link-factory` links | native: links registry-confirmed before `Ok` |
| Destroy route | module unload | `destroy_object` / stream disconnect | native: removal registry-confirmed before `Ok` |
| Default sink read | `pactl info` | `default.audio.sink` metadata listener | native updates live |
| Default sink write | `pactl set-default-sink` | metadata write + readback | native verifies the listener's readback |
| Volume read | `pactl get-sink-volume` | node `Props` enum (parsed) | both percent-level |
| Volume write | `pactl set-sink-volume` | node `Props` write + parsed event readback | native verifies readback per write |
| Volume capability probe | none | delta-restore write + route hardware flag | hardware ONLY from a hardware-flagged route |
| Branch gates (strict barrier) | refused (logged) | hold/release/state per branch | legacy degrades to the sink-side gate |
| Branch software gain | refused (logged) | identical gain on every branch | legacy falls back to sink-volume percent |
| Foreign module reconciliation | `pactl list short modules` | not applicable (no modules) | native answers `supports_module_reconcile=false` |
| Loopback latency | `latency_msec=...` arg | `node.latency` on the playback stream | clamped to the graph's quantum bounds |

**Default backend: `legacy`.** The native backend is feature-complete and
live-verified (see `asha-audio/tests/pw_live_routes.rs`), but the flip to
`native-preferred` requires the full regression gate — including
GUI-under-Xvfb and the asha-sink live suites on the target hardware — to
pass on the same image first. Not flipped in this change.

The strict barrier on the LEGACY backend: the branch-gate calls REFUSE;
`hold` logs the refusal once and proceeds, and the release path treats
"branch state unavailable" the same way (logged once, the sink-side gate
remains the only forwarding gate). A refusal is never swallowed and never
counted as success.
