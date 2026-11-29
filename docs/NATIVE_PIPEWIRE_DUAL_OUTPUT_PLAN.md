# Native PipeWire Dual-Output Backend — Source-Verified Implementation Plan

Status: **planning document, no implementation started**.
Date: 2026-11-27.
Tree audited: `work/pw-gtk-verified/asha_manager` (outer git repo `commit cdb1d5f "Initial commit"`, working tree of this subtree clean).

## Evidence conventions

Every claim in this document is tagged:

* **VERIFIED** — confirmed directly in source or tests of the audited tree, with `file:line`.
  Paths are relative to the repository root (`asha-rust/crates/...`, `docs/...`).
* **PIPEWIRE API** — standard PipeWire / pipewire-rs surface, not yet exercised by this
  codebase; must be confirmed against the vendored `pipewire` crate 0.10.1 at the start of
  implementation (the crate source is not cached in this sandbox; `Cargo.lock` pins
  `pipewire 0.10.1`).
* **PROPOSED** — recommended design, not implemented anywhere yet.
* **UNKNOWN** — cannot be established from available evidence; listed in §14.

---

## 1. Executive summary

The repository already contains the *right* seams for a native PipeWire backend: a
`RoutingBackend` trait shared byte-for-byte with a pactl implementation
(`asha-audio/src/routing.rs:100-154`), a session-level backend selector with a one-shot
native→legacy fallback (`routing.rs:460-516`, wired in
`asha-app/src/app/routing_wiring.rs:48-193`), a live-verified native null-sink
(`asha-audio/src/pw.rs:337-368`, live test `asha-audio/tests/pw_live_registry.rs`), a
process-internal forwarding gate with generation/epoch semantics
(`asha-sink/src/gate.rs`, `asha-app/src/app/forwarding.rs:840-944`), and a single
recovery coordinator (`asha-app/src/app/stream_control.rs:4-45`) that already implements
an acknowledged HOLD → STOP → RESTART → wait-ready → guarded RELEASE sequence.

What is actually missing — and this corrects the earlier unverified planning report:

1. **Four native operations are stubs that report success without effect**
   (**VERIFIED**, §3, §4): `create_loopback`, `create_combined`, `set_default_sink`,
   and volume write return `Ok` while creating nothing. `default_sink()` always returns
   `None` because no metadata listener ever populates it (`asha-audio/src/pw.rs:94`,
   `436-438`). The first implementation phase must make these honest *before* anything
   else, because a `native-preferred` session today silently routes no audio.
2. **The strict dual-device barrier does not exist anywhere.** The dual start is
   concurrent and per-side best-effort: side 2 is optional (`AUDIO.START_MIN_SIDES`
   default `1`, `asha-audio/src/combiner.rs:1023-1027`), the combined sink is created
   "over exactly the ready sides" (`combiner.rs:1176-1186`), and a `ReadyTargetPending`
   side's "loopback idles until the target appears, then flows"
   (`combiner.rs:1487-1490`). Nothing prevents one branch from playing while the other
   is held or missing; the only forwarding gate lives *inside the sink process*
   (`asha-sink/src/gate.rs:31-33`) and covers only the ASHA branch.
3. **The two "generations" that stale-proof acknowledgements already exist** —
   the engine's job generations (`stream_control.rs:496-503, 842-845`) and the gate
   epoch/token pair (`forwarding.rs:840-869, 902-944`). The barrier design reuses them
   instead of inventing a new coordinator (§6, §7).
4. **Physical-output volume is not a GUI control at all today.** The GUI's volume
   controls are ASHA GATT volume (ACP Start byte) and GATT microphone volume
   (`asha-gui/src/original/host_original.rs:773-827`, `asha-app/src/app/gui.rs:480-597`);
   pactl-level sink volume appears only as save/restore around loopback creation
   (`asha-audio/src/combiner.rs:240-255`) plus the optional `LOOPBACK_VOLUME` module
   argument (`routing.rs:79-81`). A combined-output slider is new work (§9, §10).

Answer to the standing question *"can HOLD/RELEASE be an option?"*: **yes, and it
already is one** — `FORWARDING_HOLD.ENABLED` (default **false**) disables the whole
hold/release protocol and the engine "proceeds without the gate"
(`stream_control.rs:1029-1034`; `docs/forwarding_hold.md:24`). The dual-device barrier
proposed here follows the same pattern: a config key selects strict / per-branch / off,
with the strictness of the invariant documented per mode (§7.4).

Recommended order (§13): honest stubs → native default-sink + volume (server-verified)
→ native loopback → combined output with per-branch gates → barrier coordinator
integrated into the existing engine → restart/disconnect recovery → hardware-volume
verification and unified fallback → parity tests, docs, default flip to
`native-preferred`. pactl remains selectable as `legacy` **forever**
(`routing.rs:12-15`).

---

## 2. Repository and build environment (verified)

| Item | Fact |
| --- | --- |
| Tree | `work/pw-gtk-verified/asha_manager` inside the `/home/z/my-project` git repo; commit `cdb1d5f` ("Initial commit"); this subtree is untracked in that repo and has no inner `.git`; no modifications were made during this audit. |
| Workspace | `asha-rust/` Cargo workspace, 12 crates, `default-members` excludes `asha-mock-bluez` (`asha-rust/Cargo.toml:8-28`). |
| Relevant crates | `asha-audio` (routing policy), `asha-sink` (sink core + PipeWire frontend), `asha-sink-app` (sink binary), `asha-app` (manager + GUI host), `asha-gui` (GTK), `asha-protocol` (control protocol), `asha-config` (registry). |
| PipeWire binding | `pipewire = { version = "0.10", optional = true }` in `asha-sink` and `asha-audio`; `Cargo.lock` pins **`pipewire 0.10.1`**. `asha-app` re-exports the feature: `pipewire = ["asha-audio/pipewire"]`, default `["gui"]` (`asha-app/Cargo.toml:14-23`). The feature is **off by default** everywhere (`asha-audio/Cargo.toml` feature comment). |
| libpipewire | Not on the default `pkg-config` path in the audit sandbox; a sysroot `.pc` exists (`work/pw-pkgconfig/libpipewire-0.3.pc`, **Version 1.4.2**, prefix `work/phase66-debs/sysroot/usr`). The null-sink path was "live-verified against a private PipeWire 1.4.2/WirePlumber 0.5.8 graph" (`CHANGELOG.md`, 2026-11 section). `asha-audio/src/pw.rs:8-11` additionally claims compile-verification against libpipewire 1.0.5. |
| Toolchain | `rust-version = "1.75"`, edition 2021, resolver 2 (`asha-rust/Cargo.toml:33-37`). |
| Test infrastructure | Live PipeWire tests already exist and share `asha-sink/tests/common/live_graph.rs` (private D-Bus + `pipewire` + `wireplumber` in a tempdir, forced rate/quantum, process-global serialization mutex) — reusable for the new suites (§12). |
| Docs conventions | Flat `docs/` directory; UPPER_SNAKE topic docs plus lowercase behaviour notes, indexed by `docs/README.md`. This document follows that convention. |

---

## 3. Verified current architecture

### 3.1 Component map and ownership

| Component | File | Owns |
| --- | --- | --- |
| Routing backend boundary | `asha-audio/src/routing.rs:100-154` | The `RoutingBackend` trait: `list_sinks`, `describe_sinks`, `default_sink`, `list_modules`, `create_null`, `create_loopback`, `create_combined`, `set_default_sink`, `sink_volume_percent`, `set_sink_volume_percent`, `unload`, `shared_handle`, `event_source`. |
| Legacy pactl backend | `asha-audio/src/routing.rs:164-356` | `PactlBackend<R: PactlRunner>` — same argv as before, wire-compatible. |
| Native backend | `asha-audio/src/pw.rs` | `NativeBackend` (one `MainLoopRc`+`ContextRc`+core on a dedicated loop thread, commands via `pw::channel`), registry listener, null-sink materialization. |
| Backend selection | `asha-audio/src/routing.rs:460-516`; wiring `asha-app/src/app/routing_wiring.rs:48-193` | `AUDIO.BACKEND` (`legacy`/`native-preferred`/`native-only`) + `AUDIO.NATIVE_FALLBACK_POLICY` (`once`/`fail`), resolved **once per session**; per-operation failures are surfaced, never switched. |
| Topology state machine | `asha-audio/src/combiner.rs:452-473` | `Combiner` (single-owner `&mut self`), `Topology` defaults `asha_null`→`asha_sink`, `bt_null`→`bt_sink`, `comb=combined_asha` (`combiner.rs:147-165`). |
| Target identity | `asha-audio/src/device_registry.rs` | `TargetSelector` (`name`/`description`/`default`/`auto`), `ResolvedTarget` with per-target generation + anti-redirect guard. |
| pactl events | `asha-audio/src/pulse_subscribe.rs` | `PulseSubscriber` spawning `pactl subscribe`; `PulseEvent` incl. `ServerRestarted`. |
| Manager event serialization | `asha-app/src/app.rs:779-798, 1437-1491` | One `"asha-event-worker"` thread; all `ManagerEvent`s serialized. |
| Single recovery coordinator | `asha-app/src/app/stream_control.rs:4-45` | `StreamControlEngine` — one worker, one job at a time; jobs carry generations; owns **when** to hold/stop/start/release. |
| Gate client | `asha-app/src/app/forwarding.rs` | `ForwardingGate` client: `op_lock` + epoch/token; HOLD requires `OK HELD`; RELEASE only via `release_if_current` (§7). |
| Sink process | `asha-app/src/sink.rs` | `AshaProcessManager` — ONE sink process, single-session (`sink.rs:472-521`); `--volume`, `--silence_hold` args; kill ladder; stdin `VOLUME <i8>`. |
| Sink control server | `asha-protocol/src/server.rs`, `request.rs:169-226` | `HOLD`/`RELEASE`/`STATE`/`PING`/`STREAM`/`RESTART`/`SUBSCRIBE` over `$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock`. |
| Sink forwarding gate | `asha-sink/src/gate.rs` | Lock-free `(held, generation)`; `with_open_generation` at the single choke point `Device::send_audio` (`asha-sink/src/device.rs:960-968`). Holding suppresses audio delivery only — never PipeWire, never the ASHA link (`gate.rs:31-33`). |
| Sink aggregator | `asha-sink/src/aggregator.rs` | `StreamView` (`None/Stopped/Starting/Streaming/Mixed`), generation = completed device restarts; publishes `EVENT V1` lines. |
| Sink PipeWire frontend | `asha-sink/src/pw.rs` | One `pw::stream::StreamRc` per hi-sync pair, `node.name = asha_<hisync>`, `S16P/16 kHz/FL,FR`, `RT_PROCESS` data thread, no reconnect by design (manager supervises the process). |
| Lifecycle observation | `asha-audio/src/lifecycle.rs` + `asha-app/src/app/device_lifecycle.rs:4-16` | `DeviceLifecycleTable` — explicitly "the record the GUI and the logs read, **never a competing lifecycle coordinator**"; per-device generations. |
| GUI | `asha-gui/src/` | GTK4 in-process, no `.ui` files; two designs via `GTK.DESIGN` (default `original`); GATT volume/mic sliders; latency block hidden by default (`GTK.SHOW_LATENCY_CONTROLS` default `false`). |

### 3.2 What the native backend really does today

**VERIFIED** (`asha-audio/src/pw.rs`):

* `create_null` materializes a **real node** — `core.create_object::<pw::node::Node>(
  "adapter", props)` with `factory.name=support.null-audio-sink`, `media.class=Audio/Sink`,
  `node.name`, `node.description`, `audio.position=FL,FR` (`pw.rs:337-368`). Live-verified:
  creation produces a registry `New` event + snapshot entry, `unload` a `Remove` event
  (`asha-audio/tests/pw_live_registry.rs`, sections C/D/D2). No `object.linger`; node
  lifetime = the backend's proxy.
* Registry listener snapshots `Audio/Sink` nodes and fans `PulseEvent::Sink
  {New|Remove}` to per-caller event sources (`pw.rs:243-280`, `570-577`).
* Core error listener: `id == PW_ID_CORE && res == -EPIPE` → `disconnected = true`,
  broadcast `PulseEvent::ServerRestarted`, quit the loop (`pw.rs:286-295`).
* **Stubs that lie** (`create_object`/`Ok` without effect):
  * `Cmd::CreateLoopback` — records a `RouteState`, `node: None`, replies `Ok(id)`
    (`pw.rs:369-383`). The module doc itself says "they create NO PipeWire objects"
    (`pw.rs:24-25`).
  * `Cmd::CreateCombined` — same, record-only (`pw.rs:384-398`).
  * `Cmd::SetDefaultSink` — "Accepted without effect" (`pw.rs:399-404`).
  * `Cmd::SetSinkVolume` — "accepted without effect" (`pw.rs:405-412`).
  * `sink_volume_percent` — always `Ok(None)` (`pw.rs:542-549`).
  * `default_sink()` — reads `Inner.default_sink`, which **no listener ever writes**
    (`pw.rs:94`, `436-438`): permanently `None`.
* `create_null`'s `Ok` is returned **without waiting for the server-side registry
  confirmation** — creation is asynchronous; the module comment acknowledges this
  ("Creation is asynchronous server-side; the registry listener observes the node",
  `pw.rs:332-336`). For server-acknowledged semantics the backend must round-trip
  (PIPEWIRE API: `pw_core_sync` + done callback, or await the registry event) — §5.

### 3.3 Where audio actually flows (and where it can leak)

`app stream → combined_asha (combine module) → per-side null sink → module-loopback →
target node` — targets are resolved PipeWire sink **nodes**: branch A is the sink
process's `asha_<hisync>` node (`asha-sink-app/src/main.rs:208-216`), branch B is any
other sink (default spelling `bt_sink`). Once loopback modules exist, audio flows into
the targets **unconditionally**; the only gate in the whole chain is inside the sink
process (AS branch). The B branch has **no gate at all** — this is the audio-leakage
hole the strict barrier must close (§6).

### 3.4 Concurrency model (verified)

* Combiner: single-owner `&mut self` behind one `Arc<Mutex<Combiner>>`; the
  `"asha-audio-start"` thread holds it across a whole dual start; sides run on
  `std::thread::scope` with per-side backends (`combiner.rs:1033-1103`;
  `asha-app/src/app.rs:2575-2578`).
* Engine: one worker thread, one job; `Job`s carry generations; staleness checked at
  every phase (`stream_control.rs:496-503, 842-845`).
* Gate client: `op_lock` serializes hold/release round trips; the connection handle is
  taken out of `inner` for I/O so no lock is held across the wire
  (`forwarding.rs:679-683, 751-757`).
* Device events: one `"asha-event-worker"` serializes all manager events
  (`app.rs:779-798`).

This answers the serialization question for the barrier: it must join the engine's
single-worker discipline, not add a second concurrent decision-maker (§6.3).

---

## 4. pactl operation inventory and migration matrix

All pactl execution goes through `SubprocessRunner` (`asha-audio/src/combiner.rs:1779-1851`):
30 s default timeout, pidfd-based bounded wait, kill on timeout, **exit status not
inspected** (stdout is returned regardless), no env/UID manipulation. `PactlProtocol`
defaults are pinned at `combiner.rs:97-125`. **Finding:** the `AUDIO.ROUTING.PACTL_*`
protocol keys are registered in `asha-config/src/registry.json` but never loaded — the
app passes `PactlProtocol::default()` at both construction sites
(`asha-app/src/app.rs:392`, `app.rs:2712`); only `AUDIO.PACTL_CMD` (binary) is honored
(`app.rs:373-384`). `PactlBackend::describe` overstates this
(`routing.rs:193`).

| # | pactl invocation | Exact argv | Callers | Success detection | Native replacement | Verification gap |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | `pactl list short sinks` | protocol `list_short_sinks` | target wait (`combiner.rs:1425-1480`), monitor passes, `TargetPair::refresh` | output parse, always `Ok` | registry snapshot (`list_sinks`) — **implemented** | none (live-verified) |
| 2 | `pactl list sinks` | `list_short_sinks` minus `"short"` (`routing.rs:212-213`) | `describe_sinks` for Description selectors | errors only on empty output | registry snapshot with descriptions — **implemented** | none |
| 3 | `pactl get-default-sink` | protocol `get_default_sink` | `TargetPair::refresh` (Default selector) | trim; `None` if empty | `default.audio.sink` metadata read — **stub, always None** | needs metadata listener |
| 4 | `pactl list short modules` | protocol `list_short_modules` | zombie reconcile (`combiner.rs:605-652`) | tab-column parse, always `Ok` | no-op (`list_modules` returns empty; `supports_module_reconcile() == false`, `pw.rs:505-512`) | n/a by design |
| 5 | `pactl load-module module-null-sink sink_name=<n> sink_properties="device.description='<d>'"` | `routing.rs:271-283` | `Sink::create_null` (`combiner.rs:257-277`) | `parse_module_id` — first integer in reply | `core.create_object("adapter", support.null-audio-sink)` — **implemented** | no server ack before `Ok` (§5) |
| 6 | `pactl load-module module-loopback source=<n>.monitor sink=<t> latency_msec=<l> [volume=<v>] [channel_map=<m>]` | `routing.rs:285-310` | `Sink::create_loopback` (`combiner.rs:279-322`) | `parse_module_id` | in-process branch streams (§6.4) — **NOT implemented (lying stub)** | everything |
| 7 | `pactl load-module module-combine-sink sink_name=<c> slaves=<s1[,s2]> sink_properties=...` | `routing.rs:312-325` | `CombinedSink::create` (`combiner.rs:384-406`) | `parse_module_id` | combined virtual sink + fan-out (§6.4) — **NOT implemented (lying stub)** | everything |
| 8 | `pactl set-default-sink <combined>` | `routing.rs:327-331` | after successful combine load (`combiner.rs:398-401`) | **fire-and-forget, always `Ok`** | metadata write + readback (§5) — **stub** | server-verified write |
| 9 | `pactl get-sink-volume <target>` | protocol `get_sink_volume` | `save_original_volume` (`combiner.rs:240-249`) | regex `Volume: front-left: N / M%` | node/route Props read — **stub `Ok(None)`** | readback |
| 10 | `pactl set-sink-volume <target> <pct>%` | `routing.rs:339-349` | `restore_original_volume` on side cleanup (`combiner.rs:251-255`) | **fire-and-forget** | node/route Props write — **stub** | write+readback |
| 11 | `pactl unload-module <id>` | protocol `unload_module` | cleanups, stop paths, zombie reconcile | **fire-and-forget** | `core.destroy_object(node)` — implemented for null-sinks only; record-only ids silently "succeed" | registry Remove confirmation |
| 12 | `pactl subscribe` (long-lived) | `PulseSubscriber` (`pulse_subscribe.rs:247-253`), own process group | monitor + dual-start event waits | reader thread; child exit → `ServerRestarted` + respawn | registry listener — **implemented** (`pw.rs:243-280`) | none |

`pw-cli` is used **only by tests** as an observation tool (`asha-sink/tests/pw_integration.rs:83-119`,
`asha-audio/tests/pw_live_registry.rs:99-114`), never in production paths.

**pactl as legacy:** the selection mechanism already exists and is permanent:
`AUDIO.BACKEND=legacy` keeps `PactlBackend`; `routing.rs:12-15` — "It remains available
forever behind `AUDIO.BACKEND = legacy`". Making pactl *the* legacy backend is therefore
not a change but a completion: finish native parity (§12, P8 gate) and flip the
documented default from `legacy` to `native-preferred`.

---

## 5. Native PipeWire API feasibility matrix

Bindings: `pipewire` crate 0.10.1 (**VERIFIED** via `Cargo.lock`). Already exercised and
live-verified in this codebase: `pw::init`, `MainLoopRc`, `ContextRc`, `connect_rc`,
`get_registry_rc`, `add_listener_local` (registry + core error), `pw::channel`,
`core.create_object::<pw::node::Node>("adapter", props)`, `core.destroy_object`,
`pw::stream::StreamRc` + local listener + `connect(Direction::Input, ...)` with
`RT_PROCESS` (`asha-sink/src/pw.rs:357-481`), `properties!` macro, S16P enum-format pod
building (`asha-sink/src/pw.rs:595-614`).

| Need | API object | Status | Verification mechanism required |
| --- | --- | --- | --- |
| Server-acknowledged object creation | `pw_core_sync` + core `done` callback (round-trip) or awaited registry event | **PIPEWIRE API** (not used yet) | mandatory for every create/destroy before `Ok` is returned — closes the "API call ≠ server success" gap for `create_null` too |
| Default sink | metadata object (`metadata.name == "default"`), key `default.audio.sink` — key attested in-repo (`asha-audio/src/pw.rs:94`) | **PIPEWIRE API** for the proxy/set API | write → `pw_core_sync` → readback; subscribe to metadata property events for external changes (WirePlumber) |
| Sink volume write/read | `SPA_PARAM_Props` (`channelVolumes`/`volume`) on the target **node** proxy; `SPA_PARAM_Route` on **device** proxies for route/hardware volumes | **PIPEWIRE API** | write → sync → readback within tolerance; capability probe protocol §9.3 |
| Loopback (route) | in-process capture stream from the null sink monitor (`PW_KEY_STREAM_CAPTURE_SINK`) + playback stream into the target; or `link-factory` objects | **PIPEWIRE API** (`link-factory` object type; capture-sink key) | stream state `Streaming` + frame counters; registry link events |
| Combined sink | adapter null-sink node (implemented today) + fan-out via branch streams / links | partially **VERIFIED** (null-sink), remainder **PIPEWIRE API** | registry `New` for the combined node + per-branch stream readiness |
| Per-branch gate | data-callback gate (same pattern as `asha-sink/src/gate.rs`) — no extra API | **VERIFIED pattern** | atomic `(held, generation)` — real-time-safe, proven in-repo |
| Channel restriction | `audio.position` on node props (**VERIFIED** for null-sink, `pw.rs:344`); EnumFormat positions (**VERIFIED** for streams, sink `pw.rs:600-604`) | VERIFIED pattern | negotiated format assertions (resample suite already does this) |
| Per-branch latency | `PW_KEY_NODE_LATENCY`/target latency on branch streams | **PIPEWIRE API** (key) | negotiated latency via `pw-dump` (test infra already uses it) |
| Resampling / independent clocks | adapter/audioconvert in the graph — the sink already relies on this (48k→16k verified, `asha-sink/tests/pw_live_resample.rs:4-35`) | **VERIFIED** delegation | least-squares fidelity comparisons in live tests |
| Stream (de)activation | `pw_stream_set_active` | **PIPEWIRE API** | state-change assertions |

Unknowns to resolve at P1 by reading the vendored crate (not cached in this sandbox):
exact pipewire-rs 0.10.1 surface for metadata proxies, `pw_core_sync`, node param
setting, link creation, and `set_active`. No design decision below depends on an
unverified API being *shaped* a particular way — only on it *existing*; if one does
not, the fallback is spelled out in §14.

---

## 6. Proposed dual-output architecture

### 6.1 Decision: module-based fan-out vs in-process forwarding engine

`libpipewire-module-combine-stream` (a session-module that fans one capture stream out
to N playback streams) **cannot** satisfy the strict requirements: it exposes no
per-branch readiness acknowledgement, no per-branch failure barrier, no branch-level
gate the manager can hold, and no coordinated release — the exact primitives the task
demands (branch acks, barrier epochs, global gate). **PROPOSED: reject it as the
primary mechanism.** The in-process engine is also *already the documented direction of
this codebase*: `asha-audio/src/pw.rs:44-47` — "one playback route per side targeting
the resolved device node (the `module-loopback` replacement…) + one combined virtual
sink stream whose buffers feed the two side routes (the `module-combine-sink`
replacement)". The critical addition this plan makes to that sketch: **each branch is a
stream pair our process owns, so the branch data callback can carry a gate** — the
proven `asha-sink/src/gate.rs` discipline — which a pure link-based route cannot offer
(links are dumb server-side objects; destroying/recreating them is not a gate).

### 6.2 Ownership diagram

```mermaid
flowchart TB
    subgraph SINK["asha-sink-app process (unchanged)"]
        SG["ForwardingGate (sink)"] 
        AGG["Aggregator + Device state machines"]
        PWFE["pw.rs stream frontend (asha_<hisync> node)"]
        CS["ControlServer: HOLD/RELEASE/STATE/PING/STREAM/RESTART/SUBSCRIBE"]
    end
    subgraph MGR["asha-manager process"]
        E["StreamControlEngine — the single recovery coordinator
            (owns WHEN: hold/stop/start/release; job generations)"]
        B["CombinedOutputBarrier (NEW, asha-app/src/app/combined_output.rs)
            routing-gate extension owned by the engine:
            branch table, barrier epochs, per-branch acks,
            the ONLY path that opens the routing gate"]
        FG["ForwardingGate client (epoch/token)"]
        CMB["Combiner (topology policy; unchanged ownership)"]
        NB["NativeBackend (asha-audio/src/pw.rs):
            null sinks, branch stream pairs, combined node,
            metadata, volume Props — with per-branch gates"]
        TGT["TargetPair / DeviceLifecycleRegistry (observation)"]
        GUI["asha-gui (volume sliders; no backend ownership)"]
    end
    E -->|"job phases H/S/R"| B
    B -->|"open/close routing gate"| NB
    B -->|"gate client"| FG
    FG <-->|"control socket"| CS
    E -->|"recovery policy"| CMB
    CMB -->|"DualStartReport / SideOutcome"| B
    CMB -->|"create/unload"| NB
    TGT -->|"resolution + phases"| B
    GUI -->|"combined volume (§9)"| NB
    SG -->|"suppresses L2CAP delivery"| AGG
    PWFE -->|"S16P 16k"| AGG
```

Rules (**PROPOSED**, grounded in the verified ownership above):

* **Who can open the global forwarding gate:** exactly one path — the barrier's release
  step, itself only reachable from the engine's guarded release
  (`release_if_current` epoch check, `forwarding.rs:902-944`) *and* the barrier's own
  both-branches-verified state. Nothing else calls the sink `RELEASE` for routing
  purposes, and nothing opens the branch gates at all except the barrier.
* **Who owns recovery policy:** unchanged — the engine (`stream_control.rs:4-45`,
  "the single recovery coordinator"). The barrier is a *gate owner*, not a coordinator:
  it has no timers of its own beyond barrier ack deadlines, it never reconnects
  anything, and it executes inside engine jobs.
* **Topology creation** stays in the `Combiner`; **connection policy** stays in the
  connection `Coordinator`; **observation** stays in `DeviceLifecycleRegistry`
  (explicitly non-coordinating, `device_lifecycle.rs:4-10`). No new competitor.
* **Volume** interacts with lifecycle only through the barrier's serialization (§9.5):
  volume commands never gate/un-gate branches and never hold the engine's locks across
  I/O.

### 6.3 Serialization strategy

The barrier joins the **existing** serialized domains instead of creating a new one
(§3.4): engine jobs run one-at-a-time on `"asha-stream-control"`; the barrier's state
lives behind one `Mutex` touched (a) from engine jobs, (b) from the combiner-completion
path on `"asha-audio-start"` (which already feeds `DeviceLifecycleRegistry`
synchronously, `app.rs:2611`), and (c) from the event worker for registry/target
events. All of these already serialize through existing locks; the barrier adds no new
thread. STOP preempts RELEASE exactly the way it does today: the engine's `stale()`
generation check aborts in-flight phases and "the gate stays held: the newer operation
owns it" (`stream_control.rs:1090-1094`) — the barrier inherits that discipline; a
STOP during RELEASE aborts the release epoch (both branch gates stay closed) and the
stop proceeds.

"Dispatching two messages back-to-back" is never treated as atomic: partial completion
is safe because the **global gate is closed while any barrier epoch is open** — a
branch that completed its release simply waits at the closed gate; the gate is a
server-side/branch-side predicate, not a message-order hope. This mirrors the verified
sink-gate contract (`with_open_generation` re-checks the generation under the send
mutex immediately before the transport send, `asha-sink/src/gate.rs:80-89`).

### 6.4 Native branch anatomy (one per side)

**PROPOSED**, reusing verified primitives:

1. Null sink per side — already implemented (`create_null`).
2. **Branch stream pair** owned by the native backend, per side:
   * capture stream from the side null sink's monitor (`PW_KEY_STREAM_CAPTURE_SINK`,
     PIPEWIRE API) — channel-restricted for `RoutingMode::Separate` by taking only the
     configured channel (the codebase already does per-plane extraction and mono-mix:
     `asha-sink/src/pw.rs:641-680`, `device.rs:990-994`);
   * playback stream into the resolved target node (`AUTOCONNECT`, `PIPEWIRE API`;
     the target's adapter performs rate/format conversion — same delegation the sink
     uses, live-verified by `pw_live_resample.rs`);
   * **branch gate** in the data path: the same lock-free `(held, generation)`
     atomic as `asha-sink/src/gate.rs` — default **closed**; opened only by the
     barrier.
   * per-branch latency: `latency_msec` from `LoopbackSpec` → `PW_KEY_NODE_LATENCY`
     on the playback stream (PIPEWIRE API) — preserving the `AUDIO.LAT1/LAT2`
     semantics and the `PL.*` latency-stepping policy that feeds `set_latencies`
     (`combiner.rs:883-972`).
3. Combined node — the combined virtual sink is itself a null-sink node (implemented
   `create_null`), fed by app streams because it is set as the default sink (metadata);
   the per-side null sinks remain the topology identity the monitor/reconciler
   (`monitor_decide`, `combiner.rs:820-853`) and `Topology` contract expect.
4. Duplicate prevention: one branch per `(null-sink, target)` identity — the combiner
   already refuses `AlreadyRunning` and pre-cleans owned ids (`combiner.rs:702-729`);
   the native backend additionally refuses a second branch for an existing
   `(source, sink)` pair. **PROPOSED.**

Clock drift and buffer accounting: each branch is independently clocked by its target
(the graph's audioconvert resamples per link — VERIFIED delegation); branch alignment
is bounded by per-branch latency settings, exactly the legacy contract. True
inter-branch *phase* alignment (sample-exact twin output) is **not** provided by
PipeWire and is not promised here; it is a real-hardware verification item (§12.4,
§14).

---

## 7. HOLD/RELEASE state machines

### 7.1 What already exists (and is reused, not duplicated)

* Wire protocol `HOLD`/`RELEASE`/`STATE`/`PING` + `SUBSCRIBE` events
  (`asha-protocol/src/request.rs:169-226`, `types.rs:206-333`) — unchanged.
* Sink gate: idempotent hold/release, generation bump on **both** transitions
  (`asha-sink/src/gate.rs:94-125`), send-serialized (`gate.rs:80-89`).
* Gate client: every `hold()` opens a **new epoch** and invalidates older release
  tokens; `release_if_current(token, guard)` re-checks under `op_lock` immediately
  before the wire request; outcomes `Released/Stale/Failed`
  (`asha-app/src/app/forwarding.rs:834-944`).
* Engine recovery sequence (Phase H hold → Phase S stop → Phase R restart/wait →
  guarded release) with per-job generations and "no release after failed start; no
  release for stale generations; no release because an unrelated device became ready"
  (`stream_control.rs:30-39, 1010-1210`).
* Readiness: sink `StreamView` must be `Streaming` with generation strictly newer than
  the hold's baseline (`forwarding.rs:1007-1029`) — event-driven via `SUBSCRIBE`.

### 7.2 Global combined-output state machine (PROPOSED)

Owned by the barrier; driven only from engine jobs and the event/completion paths.

```
STOPPED ──START──▶ STARTING ──both branches materialized──▶ WAITING_FOR_BOTH_READY
WAITING_FOR_BOTH_READY ──both ready + release barrier ok──▶ RUNNING
RUNNING ──HOLD (any source)──▶ HOLD_REQUESTED ──both acks──▶ HELD
HELD ──RELEASE request──▶ RELEASING ──both verified + both acks──▶ RUNNING
any ──branch loss / server restart──▶ RECOVERING ──re-established──▶ WAITING_FOR_BOTH_READY
any ──STOP──▶ STOPPED        any ──unrecoverable──▶ FAILED (operator attention)
DEGRADED = RUNNING with software-volume fallback (a capability flag, not a state)
```

Invalid transitions are logged and rejected (e.g. `HELD → RUNNING` directly, `STOPPED
→ RELEASING`, `RUNNING → WAITING_FOR_BOTH_READY`). The state lives beside — not
inside — the combiner's `running/starting/stopping` booleans
(`combiner.rs:459-461`), which remain the topology's own truth.

### 7.3 Per-branch state machine (PROPOSED)

```
UNRESOLVED ─target resolved─▶ RESOLVED ─null+branch streams created─▶ BRANCH_READY
BRANCH_READY ─barrier arms hold─▶ HOLD_SENT ─gate ack observed─▶ HELD_ACK
HELD_ACK ─coordinated release─▶ RELEASING ─release ack + ready─▶ ARMED
ARMED ─global gate opens─▶ FORWARDING
FORWARDING ─hold requested─▶ HOLD_SENT     any ─target/node gone─▶ UNRESOLVED(recover)
```

Branch acknowledgement identity (rejects stale results — mirrors the verified
patterns): `(branch, operation, barrier epoch, target-generation)`. The
`ResolvedTarget.generation` bump on invalidation (`device_registry.rs:134-143`,
`185-192`) is the branch's incarnation counter; the barrier epoch extends the gate
client's epoch (`forwarding.rs:842-846`). Acks arriving with an older epoch or older
target generation are dropped and logged — the same guarantee the lifecycle table
gives per device (`lifecycle.rs:135-137`).

Timeouts: per-branch ack deadline reuses the gate request timeout discipline
(`FORWARDING_HOLD.REQUEST_TIMEOUT`, default 5 s, `forwarding.rs:93`). **Timeout never
opens anything:** the branch is marked for recovery, the global gate stays closed, and
control returns to the engine's existing recovery loop (`AutoRecover` with delay and
max attempts, `stream_control.rs:820-838`). Cancellation: STOP or a newer barrier
epoch aborts in-flight acks; the aborted epoch's acks are stale by construction.
Generation invalidation: a `ServerRestarted` (native registry broadcast,
`asha-audio/src/pw.rs:286-295`) or target invalidation resets all branch states to
`UNRESOLVED` and bumps the epoch — the barrier never trusts pre-restart acks.

### 7.4 HOLD barrier (strict)

1. Any HOLD source (device request, engine recovery Phase H, operator) → **global
   routing gate closes immediately** — before any per-branch messaging, same rule the
   sink gate follows ("Holding … only suppresses audio delivery", `gate.rs:31-33`):
   both branch gates flip closed via one atomic per branch; the AS branch
   additionally gets the sink-gate `HOLD` with its acknowledged round trip
   (`forwarding.rs:840-869`).
2. HOLD is sent to both branches (branch gates +, for the AS branch, the sink gate).
3. Each acknowledgement tracked independently: branch gate state observed on the
   loop thread + (AS branch) `OK HELD` from the sink + `StreamView` state.
4. Global state = `HELD` only when both branches acknowledge.
5. Any ack failure/timeout → gate stays closed; branch → recovery; **the healthy
   branch is never resumed** (its gate stays closed — it cannot forward even if its
   own state is fine, because the global gate is a *predicate* on forwarding, not a
   message).
6. No audio leakage: closed branch gates drop buffers in the data callback
   (`with_open_generation` pattern, `asha-sink/src/gate.rs:80-89`); for the AS
   branch the sink gate additionally discards pre-encode audio while the PipeWire
   stream keeps running (`docs/forwarding_hold.md:200-204`).

Duplicate HOLD: idempotent — the sink gate is idempotent (`gate.rs:94-108`) and the
gate client's `held_by_us()` reuses an existing hold rather than re-issuing
(`stream_control.rs:1039-1044`); the barrier answers a duplicate from the in-flight
epoch.

### 7.5 RELEASE barrier (strict)

1. Global gate stays closed throughout.
2–5. Per branch: connected (target `Resolved`), ready (branch streams `Streaming`
   with observed frames — see §8 case 20), startup operations complete (topology
   reports `SideOutcome::Ready`, `combiner.rs:1484-1500`), generation current
   (target generation + barrier epoch + engine generation all match).
6. One coordinated release: the barrier arm both branches inside one engine job
   (single-threaded by construction, §6.3); per-branch messages are dispatched
   back-to-back but safety does **not** depend on their atomicity — the gate
   predicate does.
7. Gate opens only when both branches acknowledged readiness and release (both
   branch gates `ARMED` → `FORWARDING` transition authorized by the barrier).

If one branch is not ready: both stay held; the ready branch is **not** released
independently; the engine's existing recovery policy (`AutoRecover`, reconnect
flows) proceeds. `RELEASE` before startup completes is queued behind the current
start job (the engine's one-worker queue, `stream_control.rs:584-602`); STOP during
RELEASE preempts via the generation check.

Duplicate RELEASE: coalesced into the in-flight barrier epoch; a second request
returns the epoch's outcome.

### 7.6 HOLD/RELEASE as an option (answer to the standing question)

**VERIFIED precedent:** `FORWARDING_HOLD.ENABLED` (default **false**) already makes
the whole hold/release machinery optional — the engine "proceeds without the gate"
(`stream_control.rs:1029-1034`) and recovery still works gateless
(`stream_control.rs:1083-1086`). **PROPOSED:** the barrier gets the same shape:
`AUDIO.DUAL_BARRIER` = `strict` | `independent` | `off`:

* `strict` — everything above; the invariant `FORWARDING = READY_A && READY_B &&
  !HOLD_A && !HOLD_B && GLOBAL_RELEASED` holds.
* `independent` — per-branch flow control only; a branch may forward while its twin
  is held. **This deliberately violates the strict invariant** — it must be logged
  loudly at startup, exactly the way config drift is warned today
  (cf. `routing_wiring.rs:61-65`).
* `off` — no branch gates engaged; native branches behave like today's pactl
  loopbacks (documented audio-leak semantics).

What is *not* optional in any mode: the branch gates themselves (they are the flow
control), honest acknowledgement reporting, and no-false-success. Default for a
native session: `strict` (`off` preserves today's legacy behavior for parity testing).

### 7.7 Sequence diagrams

Normal cycle:

```mermaid
sequenceDiagram
    participant Dv as Devices/Targets
    participant E as StreamControlEngine
    participant B as Barrier
    participant NB as NativeBackend (branches)
    participant S as Sink (gate)
    Note over E,S: RUNNING (both branches FORWARDING, gate open)
    Dv-->>E: pause / hold trigger
    E->>B: Phase H (job gen N)
    B->>NB: close both branch gates (atomics)
    B->>S: HOLD (acknowledged, new epoch)
    S-->>B: OK HELD GEN g
    NB-->>B: branch A ack, branch B ack
    B->>E: HELD (both)
    E->>B: RELEASE (same gen N)
    B->>NB: verify both branches ready+current gen
    B->>NB: coordinated release both branches
    NB-->>B: both release acks
    B->>S: RELEASE via release_if_current(epoch)
    S-->>B: OK OPEN GEN g+1
    B->>NB: open branch gates → FORWARDING
    Note over E,S: RUNNING
```

One device ready later than the other, and disconnect-during-HOLD:

```mermaid
sequenceDiagram
    participant T1 as Branch A (target resolved)
    participant T2 as Branch B (target missing)
    participant B as Barrier
    participant E as Engine
    Note over B: RELEASING (gate CLOSED)
    T1-->>B: ready + release ack (epoch K)
    Note over B: A waits; gate stays closed
    T2-->>B: (re)appears, ready, release ack (epoch K)
    B->>E: both verified → open gate
    Note over T1,T2: alternative: B disconnects during HELD
    T2-->>B: node removed / target invalidated (gen+1)
    B->>B: branch B UNRESOLGED, epoch K+1, gate CLOSED
    E->>E: existing recovery policy (AutoRecover / reconnect)
    Note over B: stale acks from epoch K dropped
```

PipeWire restart while HELD (see §8 case 10 for the full path).

---

## 8. Failure scenario matrix

Gate default: **closed**. "Forwarding" = audio reaching either physical output.

| # | Scenario | Forwarding permitted? | Behavior (grounded in verified mechanisms) |
| --- | --- | --- | --- |
| 1 | A enters HOLD while B RUNNING | **No — off immediately** | Barrier closes both branch gates first (§7.4); B cannot forward. |
| 2 | B enters HOLD while A RUNNING | **No** | Symmetric. |
| 3 | A acks HOLD, B times out | **No** | Gate stays closed; B marked for recovery (engine `AutoRecover`); A stays held. No-false-success: `HELD` requires both. |
| 4 | A disconnects during HOLD | **No** | A's target invalidated (`device_registry.rs:134-143`); branch → `UNRESOLVED`; barrier epoch++; recovery per existing policy; B held. |
| 5 | B disconnects during HOLD | **No** | Symmetric. |
| 6 | A reconnects while B HELD | **No** | A re-resolves; both must pass a **new** RELEASE barrier before any forwarding. |
| 7 | B reconnects while A HELD | **No** | Symmetric. |
| 8 | A ready before B | **No** | `WAITING_FOR_BOTH_READY`; A's branch gate stays closed. |
| 9 | B ready before A | **No** | Symmetric. |
| 10 | PipeWire restarts while both HELD | **No** | Native core listener broadcasts `ServerRestarted` (`asha-audio/src/pw.rs:286-295`); the app already handles this for pactl via `on_audio_server_restarted` → `target_registry.on_server_restarted()` + `comb.reset_server_state()` + `try_start_combiner()` (`app.rs:1089-1091, 1117-1128`) — the barrier adds: epoch invalidation, all branch states reset, full re-materialization + new barrier before the gate reopens. Owned nodes died with the connection (no linger). |
| 11 | RELEASE before startup completes | **No** | Serialized behind the start job (one-worker queue); release barrier re-verifies `SideOutcome::Ready` for both. |
| 12 | STOP during RELEASE | **No** | STOP preempts via engine generation check ("the gate stays held: the newer operation owns it", `stream_control.rs:1090-1094`); release epoch aborted; stop proceeds. |
| 13 | Duplicate HOLD | per current state | Idempotent; answered from the in-flight epoch (§7.4). |
| 14 | Duplicate RELEASE | **No until barrier completes** | Coalesced into the in-flight epoch. |
| 15 | Stale ack after recovery began | **No** | Dropped by `(epoch, target-generation)` mismatch — the existing stale-guard pattern (`lifecycle.rs:135-137`, `forwarding.rs:909-918`). |
| 16 | Both devices disconnect simultaneously | **No** | Both branches `UNRESOLVED`; global state `RECOVERING`; `evaluate_combiner` stops the combiner when a side empties (verified connect-level gate, `coordinator.rs:1042-1057`). |
| 17 | One branch fails while forwarding | **No — off at failure detection** | Branch gate closes (HOLD path); the AS branch additionally trips the sink gate via the engine's Phase H; packet-loss policy (`packet_loss.rs`) and the sink's own failure paths (watchdog, `sink.rs:599-640`) feed the same engine. |
| 18 | Branch's PipeWire node disappears without ASHA disconnect | **No** | Registry `Remove` → target invalidation → barrier epoch++; recovery; the pactl path has the same reaction today (monitor `Sink{Remove}` → `on_sink_removed`, `app.rs:1080-1086`). |
| 19 | PipeWire reconnects, one physical device not yet available | **No** | The combiner's verified contract handles this: required-side `TargetMissing` → all-or-nothing teardown; non-required side `ReadyTargetPending` idles until the target appears (`combiner.rs:1128-1140, 1487-1490`). The barrier keeps the gate closed until both branches re-arm. |
| 20 | Branch reports ready but frames are not delivered | **No** | Readiness requires *observed frames*, not state: branch streams count delivered frames in the data callback (the sink already maintains 13 delivery counters precisely because `Streaming` ≠ delivering — `asha-sink/src/pw.rs:68-95`); a branch with zero frames within a deadline is not ready. |

Safety invariant (authoritative, enforced as a predicate on the gate, not on message
order): `FORWARDING ⇔ READY_A ∧ READY_B ∧ ¬HOLD_A ∧ ¬HOLD_B ∧ GLOBAL_RELEASED ∧
generations current`. The gate defaults to closed; individual device readiness never
overrides it.

PipeWire restart while HELD (case 10):

```mermaid
flowchart TD
    H[HELD: both branches acked, gate CLOSED] -->|core error EPIPE / registry empty| R1[ServerRestarted broadcast]
    R1 --> R2[barrier: invalidate epoch, all branches UNRESOLVED<br/>device_lifecycle.bump_generation<br/>comb.reset_server_state]
    R2 --> R3{native backend loop alive?}
    R3 -->|no: disconnected flag set| R4[fresh NativeBackend::connect<br/>session re-select]
    R3 -->|reconnected| R5
    R4 --> R5[re-materialize: null sinks, branch pairs,<br/>combined node, metadata default, volume re-apply]
    R5 --> R6[all branch acks under NEW epoch + target generations]
    R6 --> R7[full RELEASE barrier]
    R7 -->|both verified| G[gate opens: RUNNING]
    R7 -->|either not ready| W[gate stays CLOSED: RECOVERING]
```


---

## 9. Unified physical output volume

### 9.1 The three volume domains (verified, kept strictly separate)

| Domain | Path today | Notes |
| --- | --- | --- |
| ASHA GATT stream volume | GUI slider (−128..0) → GATT write of the two's-complement byte + `VOLUME <i8>` stdin → ACP Start byte / post-Start re-assert (`gui.rs:480-535`, `volume_sync.rs:97-117`, `aggregator.rs:310-327`) | per ear; persisted via `ASHA.VOLUME.SINK.SINK_VOLUME`; **unchanged** by this plan |
| ASHA microphone volume | GUI slider (0..255) → external-volume characteristic (`gui.rs:536-597`, `GATT.MIC_VOLUME_ID`/`MIC_VOLUME_SEC_ID`) | deliberately bypasses `VolumeSync` (`gui.rs:404-407`); **unchanged** |
| Combined physical output volume | does **not exist** as a control; pactl `get/set-sink-volume` only saves/restores the *target's* volume around loopback creation (`combiner.rs:240-255`) plus the optional `LOOPBACK_VOLUME` module arg | **new work** — the combined-sink slider below |

### 9.2 Policy (PROPOSED, per requirements)

* One GUI slider controls the combined output volume (logical percent 0–100).
* Application streams: 100% (never touched — nothing in the topology writes stream
  volumes today; the plan adds nothing there).
* Combined sink node: 100% — the combined null-sink's own volume is never attenuated.
* Hardware mode: identical **hardware** volume on both physical devices; branch
  software gains stay at unity.
* Software fallback (either device lacks verified writable hardware volume): both
  branches apply the **same** software gain; hardware mix on one output with software
  on the other is forbidden.
* Logical volume survives reconnects and PipeWire restarts (stored in the barrier's
  volume controller, re-applied after re-materialization — the same re-apply point as
  the topology rebuild, §8 case 10).
* Re-probe policy: hardware capability re-probed only at branch (re)materialization
  and after `ServerRestarted`, never per slider move.

### 9.3 Hardware capability detection (PIPEWIRE API + honest caveats)

The codebase currently touches **no** Props/Route parameters anywhere (verified: the
sink frontend has no `SPA_PARAM_Props` handling; the native backend's volume ops are
stubs). Therefore every capability claim below is a *probe protocol*, not an assumed
property:

1. Resolve the target node → owning `device` object (registry props, PIPEWIRE API).
2. Read the active route (`SPA_PARAM_Route`, PIPEWIRE API): does it carry volume
   props at all?
3. **Write + readback probe**: write a small, temporary volume delta, `pw_core_sync`,
   read back; a mismatch ⇒ no hardware volume. (A successful parameter submission is
   never accepted as success by itself — same rule as §5's acknowledgement gap.)
4. Classification — with the task's own caveats honored:
   * ALSA route volume: the genuine hardware-mixer path; **UNKNOWN** whether the two
     physical targets in any given deployment expose writable routes — must be
     probed per device; result recorded per branch.
   * Bluetooth remote volume (AVRCP/ASHA absolute volume) is **not** treated as
     local hardware mixer control; a BT target is classified "no verified hardware
     volume" unless the route probe proves otherwise ⇒ software fallback.
   * Node-level `SPA_PARAM_Props` volume on an adapter node may be applied in
     software by the adapter — **UNKNOWN** from the client side; therefore node-only
     volume support does **not** qualify as hardware mode.
5. Both branches verified ⇒ hardware mode; otherwise unified software mode with the
   identical linear gain on both branch playback streams.

Percent mapping compatibility note: pactl percent is on the PulseAudio volume scale
(the legacy regex parses `Volume: front-left: 65536 / 100%`, `combiner.rs:99-100`);
native `channelVolumes` are linear. The logical slider percent must map through one
documented function (PROPOSED: keep the PulseAudio cubic scale semantics for
UI continuity, converting to linear at the write boundary) so a session on either
backend presents the same slider behavior. **PROPOSED, flagged as a compatibility
concern in the parity tests.**

### 9.4 Runtime failure and transitions

Mode selection and fallback:

```mermaid
flowchart TD
    V[Slider / re-apply after restart: logical percent] --> P{probe state current?}
    P -->|materialization or ServerRestarted| PR[probe both targets:<br/>route volume write + sync + readback]
    PR -->|both verified| HW[hardware mode:<br/>write both devices, branch gains = unity]
    PR -->|either missing/mismatch| SW[software mode:<br/>identical gain on both branch streams]
    HW -->|later write fails or readback mismatches| T[transition: apply software gain to BOTH first,<br/>then drop hardware path; DEGRADED flag]
    SW --> T2[re-probe only at next materialization]
    T --> SW
```

A failed hardware write or readback mismatch mid-session: both branches flip to
software mode **atomically from the listener's perspective** — the sequence is: write
the same software gain to both branch streams first, then remove the hardware volumes
from the equation; a transient mismatch window is bounded by the two write round
trips and reported as a `DEGRADED` flag (visible in the GUI status area, §10). This
ordering guarantees no branch ever *gains* volume during the transition. Re-probe per
§9.2.

### 9.5 Isolation from lifecycle

Volume commands execute against node/stream Props only; they never touch branch gate
atomics, never hold the engine's `state` lock (the deadlock hazard documented at
`stream_control.rs:1409-1433` — read values into bindings first), and never send
HOLD/RELEASE/STOP/START. Slider moves during a barrier epoch are queued (the GUI
already throttles slider events via `PendingEvent`, `host_original.rs:789-797`) and
applied after the epoch resolves.

---

## 10. GUI control inventory

Current controls (all **VERIFIED**; no control is claimed working without its action
path):

| Control | Location | Current behavior | Intended behavior | Backend path | Tests |
| --- | --- | --- | --- | --- | --- |
| Left/Right stream volume sliders (−128..0) | `asha-gui/src/original/host_original.rs:773-799` | writes GATT byte + `VOLUME` stdin (real, verified path) | unchanged — GATT domain, not the combined output | GATT + sink stdin | `volume_start_byte.rs` |
| Left/Right microphone sliders (0..255) | `host_original.rs:804-827` | writes external-volume characteristic (real) | unchanged | GATT | GUI suites under Xvfb |
| Reconnect RSSI scale | `host_original.rs:627-634` | display-only by design (C++ parity) | unchanged (dead by design) | none | n/a |
| Latency spin1/spin2 + Apply/Reset | `host_original.rs:657-713` / `host.rs:194-239` | shown only when enabled; Apply → `Combiner::set_latencies` (real) | hidden by default (`GTK.SHOW_LATENCY_CONTROLS=false`, VERIFIED default) — matches the volume-only default window | combiner backend | existing latency tests |
| GATT volume entry + Trigger (legacy design) | `host.rs:246-273` | real (manual GATT queue) | unchanged | GATT | existing |
| Restart button (legacy design) | `host.rs:176-189` | window-only restart | unchanged | none (UI-only) | existing |
| **Combined output volume slider (NEW)** | both designs, in the volume block | **does not exist** | one slider, 0–100, drives §9's unified controller; visible in the default volume-only window | native backend volume ops (`set_sink_volume_percent`-equivalent + capability probe) | new GUI + backend tests |

UI plumbing rules that the new slider must follow (all verified patterns): writes on
a worker thread off the GUI thread (`gui.rs:407, 511-535`), throttled posting, errors
and the software-fallback state surfaced in the status area (event bus →
`glib::idle_add_once`, `host.rs:99-112`), nothing blocking the GTK main loop
(`docs/forwarding_hold.md:321-325`).

---

## 11. Exact source-file change map

No application source was modified for this plan. The changes below are **proposed**;
paths and symbols verified to exist.

| File | Change (phase) |
| --- | --- |
| `asha-audio/src/pw.rs` | The core of everything: (P1) make the four stubs honest (`Err` until implemented), add server-acknowledged creation via `pw_core_sync`/registry-await to `Cmd::CreateNull` too; (P2) metadata listener populating `Inner.default_sink` + `Cmd::SetDefaultSink` real write; (P2) volume Props read/write for `sink_volume_percent`/`SetSinkVolume`; (P3) `Cmd::CreateLoopback` → real branch stream pairs + `Cmd::Unload` destroying them; (P4) `Cmd::CreateCombined` → combined node + fan-out wiring; (P4/P5) per-branch gate atomics + branch state reporting. `RouteState`/`RouteKind` (pw.rs:451-474) grow real objects. |
| `asha-audio/src/routing.rs` | (P5) extend `RoutingBackend` with barrier hooks **using default implementations** so `PactlBackend` and all test doubles compile unchanged (public-interface preservation): e.g. `fn branch_gate_support(&self) -> bool { false }` and a branch-state query. `SinkInfo`/specs unchanged. |
| `asha-audio/src/combiner.rs` | Minimal: no state-machine redesign. (P3/P4) only where side outcomes must reflect branch readiness truthfully; `DualStartReport`/`SideOutcome` already carry what the barrier needs. |
| `asha-app/src/app/combined_output.rs` | **NEW** (P5): the barrier — global state machine (§7.2), per-branch table (§7.3), ack tracking, the only code path that opens the routing gate. |
| `asha-app/src/app/stream_control.rs` | (P5) Phase H/R extension points calling the barrier; STOP-preemption already generation-based — no new worker/thread. |
| `asha-app/src/app.rs` | (P5) construct/own the barrier; wire the combiner-completion path (`on_routing_report`, `app.rs:1393-1396, 2611`) into it; (P2) native volume wiring. |
| `asha-app/src/app/routing_wiring.rs` | (P2/P5) volume controller construction; barrier ↔ backend wiring; native-events flag already exists. |
| `asha-app/src/app/gui.rs` + `asha-gui/src/original/host_original.rs` (+ legacy `host.rs`) | (P2) the combined-output slider + fallback/error status; all existing patterns reused. |
| `asha-config/src/registry.json` | New keys: `AUDIO.DUAL_BARRIER` (`strict|independent|off`), volume-mode keys, probe/reapply keys — following the existing canonical+alias pattern. |
| Tests | `asha-audio/tests/pw_live_registry.rs` (extend), **new** `asha-audio/tests/pw_live_routes.rs`, **new** `asha-app/tests/combined_output.rs` (unit + barrier), extend `asha-app/tests/forwarding.rs`; reuse `asha-sink/tests/common/live_graph.rs`. |
| Docs | `AUDIO_PIPELINE.md`, `CONFIGURATION.md`, `README.md` (verification table), `CHANGELOG.md`, the module header of `asha-audio/src/pw.rs` (implementation-status block kept truthful per phase), and a behaviour note for the barrier following `docs/forwarding_hold.md`'s style. |

---

## 12. Testing strategy

### 12.1 Unit tests (no daemon)

* Barrier state machine: every valid transition; every invalid transition rejected and
  logged (table-driven, the way `resume_decision_truth_table` is done in
  `asha-sink/src/pw.rs:1067`).
* HOLD barrier with fake branches: ack, partial ack, timeout, duplicate, stale epoch,
  stale target-generation, simultaneous disconnect.
* RELEASE barrier: one-ready-one-not, STOP preemption mid-release, duplicate,
  release-before-start-complete.
* Volume capability matrix: hw+hw→hardware, hw+none→unified software, write-fail,
  readback-mismatch, transition ordering (no branch gains volume).
* Resource cleanup after partial creation (second branch fails ⇒ first branch's
  objects destroyed).
* Gate predicate: forwarding allowed only under the full invariant (fuzz the inputs).

### 12.2 Real-PipeWire integration tests (reuse `live_graph.rs`)

The infrastructure exists and is already proven: private D-Bus + pipewire + wireplumber
in a tempdir, forced clock rate/quantum, `pw-cli`/`pw-dump`/`pw-metadata` observation,
`ASHA_REQUIRE_LIVE_PW=1` hard-fail mode (`asha-sink/tests/common/live_graph.rs:10-60`).
New suite `asha-audio/tests/pw_live_routes.rs`:

1. Native null-sink create/destroy **with server acknowledgement** (extend
   `pw_live_registry.rs` beyond the current registry-only checks).
2. Loopback flow: null sink → branch pair → a second null sink as the "physical"
   target; assert audio arrives (least-squares fidelity like
   `pw_live_resample.rs:22-29`).
3. Combined output to two independent null-sink targets; both branches receive
   identical audio (capture both, compare).
4. HOLD immediately silences **both** branches (frame counters go to zero while
   the producer keeps playing).
5. One branch cannot forward alone: hold branch B; assert branch A's delivered-frame
   counter also stops (strict mode).
6. RELEASE waits for both: make one target late (create it after); assert no frames
   on the early branch until the late one arms.
7. Volume readback + default-sink metadata round-trip; external metadata change
   (simulating WirePlumber) is observed.
8. Node removal (target killed) → branch reset, no leak.
9. PipeWire daemon restart → `ServerRestarted` → reconstruction + new barrier before
   any forwarding.

### 12.3 Parity gate (the condition for flipping `AUDIO.BACKEND` default)

Scripted-runner equivalence: the existing wire-sequence tests already assert exact
pactl argv (`asha-audio/tests/audio_tests.rs`); the native backend gets the same
topology-level assertions expressed as graph observations. The default flips to
`native-preferred` only when 12.1+12.2 pass on the reference PipeWire 1.4.2 +
WirePlumber 0.5.8 graph, and pactl stays selectable (`legacy`) forever.

### 12.4 Real-hardware tests (manual, currently H-gates all unverified)

`README.md:30`: "No real-device verification is recorded for any version of this
code." Procedure (two physical outputs; document per `docs/HARDWARE_SUPPORT.md`
conventions):

1. Normal dual output (two targets), 10 min stability, both audible, no drift
   complaints.
2. HOLD on A (trigger via a recovery pause on the AS branch) — B must go silent
   (strict) — verify by ear + target-side meters.
3. HOLD on B — symmetric.
4. Disconnect one device during HELD; reconnect; verify no audio until both re-arm.
5. `systemctl --user restart pipewire wireplumber` while HELD; verify
   reconstruction and no audio until the new barrier completes.
6. Hardware volume mode: slider moves both outputs; readback matches.
7. Forced software fallback (`AUDIO.OUTPUT_VOLUME_MODE=software` probe override): identical
   attenuation on both, no pop/mismatch during mode transition.
8. Volume changes during playback while a HOLD barrier is in flight — no deadlock,
   applied after.
9. ASHA keep-alive/battery and GATT volume unaffected (the two domains are separate
   by construction, §9.1).

---

## 13. Phased implementation plan

Reordering note (with justification): the task's P1 ("runtime volume command path and
GUI corrections") **depends** on a native volume primitive existing (P2), because the
GATT/mic GUI work is already complete (CHANGELOG 2026-11) and the only missing runtime
volume channel is the physical-output one. So native `set_default_sink`+volume land
first, and the GUI slider follows immediately in the same phase. Everything else keeps
the task's order.

| Phase | Scope | Prereqs | Key files | Acceptance criteria | Risks |
| --- | --- | --- | --- | --- | --- |
| **P0** (done) | this audit document | — | this file | every claim tagged + referenced | — |
| **P1: honesty + acks** | stubs return `Err` until real; `create_null` returns only after server acknowledgement (`pw_core_sync`/registry-await); verify vendored-crate API surface (§5 unknowns) | P0 | `asha-audio/src/pw.rs` | no native op reports success without server confirmation; `pw_live_registry` extended with ack assertions | behavior change for anyone already on `native-preferred` (they get honest errors instead of silent nothing) — correct, and logged |
| **P2: default sink + volume + GUI slider** | metadata listener + `default_sink` truth + verified write; volume Props write/read + capability probe + unified fallback; combined-output slider wired off-thread | P1 | `asha-audio/src/pw.rs`, `routing.rs` (no trait change needed for these), `asha-app/src/app/routing_wiring.rs`, `gui.rs`, `host_original.rs`, `registry.json` | 12.2 tests 7; slider moves live graph; percent mapping documented | metadata/WirePlumber ownership fights (mitigation: subscribe + reconcile, never fight-loop) |
| **P3: native loopback** | branch stream pairs (capture-sink + playback), channel restriction, per-branch latency, duplicate prevention, unload, endpoint disappearance | P1 | `asha-audio/src/pw.rs` | 12.2 tests 2, 8; `LOOPBACK_VOLUME` semantics decided (see §14) | capture-sink key / link semantics in bindings 0.10.1 (fallback: link-factory objects) |
| **P4: combined output + branch gates** | combined node + fan-out; per-branch gate atomics; frame counters; readiness truth | P3 | `asha-audio/src/pw.rs` | 12.2 tests 3, 4, 5 (branch A silenced when B held) | real-time safety of the gate (proven pattern); inter-branch alignment bounded by latency settings |
| **P5: barrier coordinator** | `combined_output.rs`, engine phase extensions, `AUDIO.DUAL_BARRIER` | P4 | see §11 | full unit suite §12.1; 12.2 test 6; no new threads; no competing coordinator (review gate) | subtle deadlock with engine locks (mitigation: lock-order doc + the existing "read into bindings first" rule) |
| **P6: recovery** | restart/disconnect matrix end-to-end; epoch invalidation; re-materialization + volume re-apply | P5 | `pw.rs`, `combined_output.rs`, `app.rs` restart paths (reuse `on_audio_server_restarted`) | 12.2 tests 9; failure matrix rows 4–7, 10, 16–19 replayed | daemon-restart teardown timing (existing live resilience tests already cover sink side) |
| **P7: hw-volume verification** | route probes, hw-vs-sw classification, unified transitions, re-probe policy | P2 | `pw.rs` volume layer | §9.3 probe protocol implemented; fallback transitions tested | hardware volume may simply not exist on the targets ⇒ permanently software (honest, documented) |
| **P8: parity, docs, default flip, packaging** | parity gate §12.3, honest docs (`asha-audio/src/pw.rs` module header, `AUDIO_PIPELINE.md`, `CONFIGURATION.md`, `README.md`, CHANGELOG), flip default to `native-preferred`, package | P1–P7 | docs + registry default | parity gate passed; every operation's status truthfully documented; pactl documented as the legacy backend | flipping too early — gated by tests only |

---

## 14. Risks, unresolved questions, dependencies

**Architectural blockers (must be resolved before/at P1):**

1. **The native backend currently reports false success for four operations**
   (VERIFIED §3.2). Any "native" session today routes no audio while appearing
   healthy. P1 fixes the honesty first.
2. **Registered-but-unwired protocol keys** (VERIFIED §4): `AUDIO.ROUTING.PACTL_*`
   are dead config. Decide: wire them or deprecate them — do not leave the
   `describe()` overstatement (`routing.rs:193`).

**Open questions (UNKNOWN, each with an intended resolution):**

* pipewire-rs 0.10.1 surface for `pw_core_sync`, metadata set/subscribe, node
  `set_param` (Props/Route), link creation, `pw_stream_set_active` — resolve by
  reading the vendored crate at P1; fallbacks noted in §5.
* Whether `PW_KEY_STREAM_CAPTURE_SINK`-style monitor capture is the best branch
  input, vs direct `link-factory` links — decide at P3 with a live-graph spike
  (the in-process gate requirement already rules out link-only branches, §6.1).
* Hardware volume availability on realistic targets (ALSA route vs BT remote) —
  resolved by the §9.3 probe; permanent software mode is an acceptable, documented
  outcome.
* `LOOPBACK_VOLUME` module-arg semantics natively: pactl applies it at the loopback;
  the native equivalent is the branch software gain — decide whether the key stays
  meaningful in native mode or is documented legacy-only (it is empty/default-off
  today, `routing.rs:79-81`).
* WirePlumber's default-sink policy vs our metadata write: who wins over time —
  mitigation is subscribe-and-reconcile with a log, never a write fight-loop.

**Semantic risks:**

* The strict barrier **changes** the legacy contract where side 2 is best-effort
  (`AUDIO.START_MIN_SIDES=1` default, `combiner.rs:1023-1027`) — a strict-native
  session will refuse one-sided forwarding that the pactl backend allows. This is
  intentional and config-gated (`AUDIO.DUAL_BARRIER`), default `strict` only for
  native; parity testing uses `off` to reproduce legacy behavior.
* `independent`/`off` barrier modes deliberately violate the strict invariant —
  loudly logged, never silent (§7.6).
* Inter-branch sample-exact alignment is not achievable with independent device
  clocks; the plan bounds skew with per-branch latency (legacy semantics) and states
  this honestly.

**Dependencies:** libpipewire headers on the build host (the `pipewire` cargo
feature is off by default — builds stay green without it, VERIFIED
`asha-audio/Cargo.toml`); the live test graph binaries (`pipewire`, `wireplumber`,
`pw-cli`, `pw-dump`, `pw-metadata`, `pw-cat`) already detected by
`live_graph.rs:42-50`.

---

## 15. References

**Primary sources (this tree, all VERIFIED, line numbers as of this audit):**

* `asha-audio/src/routing.rs` — `RoutingBackend` trait (100-154), `PactlBackend`
  (164-356), `BackendMode`/`FallbackPolicy`/`select_backend` (361-516).
* `asha-audio/src/pw.rs` — native backend: connect (145-193), loop thread
  (208-313), registry/core listeners (238-295), command handling incl. the four
  stubs (316-444), route records (451-474), trait impl (476-577).
* `asha-audio/src/combiner.rs` — `PactlProtocol` defaults (70-125), `SubprocessRunner`
  (1779-1851), `Combiner` (452-473), `start_opt` (702-801), `start_dual`
  (1033-1198), `stop_dual` (1257-1308), side outcomes (1484-1538), monitor
  (820-875), latency (883-989).
* `asha-audio/src/pulse_subscribe.rs` — subscriber (169-228), events (31-102).
* `asha-audio/src/device_registry.rs` — selectors/identity (35-225).
* `asha-audio/src/lifecycle.rs` — phases/acks/generations (30-341).
* `asha-app/src/app/routing_wiring.rs` — selection wiring (48-193), targets
  (229-327).
* `asha-app/src/app/stream_control.rs` — engine (4-45), jobs/generations
  (496-503, 842-845), recovery (1010-1210), auto-recover (820-838).
* `asha-app/src/app/forwarding.rs` — wire grammar (15-33), hold/epoch
  (834-869), `release_if_current` (902-944), readiness (1007-1129).
* `asha-app/src/sink.rs` — single-session manager (472-521), launch args
  (157-194), kill ladder (1460-1491).
* `asha-app/src/app.rs` — event worker (779-798), server-restart handling
  (1089-1128), combiner start thread (2545-2641).
* `asha-app/src/app/device_lifecycle.rs` — non-coordinating registry (4-16, 105-112).
* `asha-app/src/coordinator.rs` — connect policy (475-511), combiner evaluation
  (1148-1163).
* `asha-protocol/src/request.rs` — command surface (169-226);
  `asha-protocol/src/types.rs` — `StreamView`/commands (39-78, 206-333).
* `asha-sink/src/gate.rs` — the gate (34-125); `asha-sink/src/device.rs` —
  choke point (960-1024); `asha-sink/src/pw.rs` — stream frontend (221-481,
  595-680, counters 68-95); `asha-sink/src/aggregator.rs` — views/events
  (277-308, 330-356).
* `asha-sink-app/src/main.rs` — composition (52-305), stdin volume (281-296).
* GUI: `asha-gui/src/original/host_original.rs` (587-652, 729-834),
  `asha-gui/src/host.rs` (147-330), `asha-app/src/app/gui.rs` (374-398, 480-597),
  `asha-app/src/app/volume_sync.rs` (97-117).
* Tests: `asha-audio/tests/pw_live_registry.rs`, `asha-sink/tests/pw_integration.rs`,
  `asha-sink/tests/common/live_graph.rs`, `asha-sink/tests/pw_live_resample.rs`,
  `asha-sink/tests/volume_start_byte.rs`, `asha-app/tests/forwarding.rs`,
  `asha-app/tests/dual_device_lifecycle.rs`.
* Docs: `docs/forwarding_hold.md`, `docs/startup_volume.md`,
  `docs/stream_events_protocol.md`, `docs/AUDIO_PIPELINE.md`,
  `docs/README.md`, `README.md` (verification status), `CHANGELOG.md` (2026-11).
* Config: `asha-config/src/registry.json` (AUDIO.BACKEND family), `Cargo.lock`
  (pipewire 0.10.1), `asha-rust/Cargo.toml`.

**External:** none opened during this audit; every PipeWire API item above is tagged
**PIPEWIRE API** and must be confirmed against the vendored crate 0.10.1 / the
reference PipeWire 1.4.2 daemon during P1 before use.

---

*Planning only — no application source code was modified to produce this document.
Implementation starts only after approval.*


