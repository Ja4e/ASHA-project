# GNOME System Volume Integration — Investigation Report

Question investigated: **can GNOME's normal system volume slider own the
actual output volume — ideally the physical hardware mixer — while ASHA
Manager stops introducing a competing control?**

Scope note on honesty: this sandbox has **no physical audio hardware**
(`/dev/snd` does not exist — verified) and no GNOME session. Everything
about the *mechanism* below was verified live on a real
PipeWire 1.4.2 + WirePlumber 0.5.8 graph (the same versions the
application targets), including the exact control path GNOME uses. Every
claim about physical *hardware mixers* is clearly marked as not
verifiable here, with the precise reason and what would verify it.

---

## 1. How GNOME's volume slider actually works (verified live)

GNOME Shell's slider (and GNOME Settings, and anything using libpulse's
`pa_context_set_sink_volume_by_name`) speaks the **PulseAudio protocol
to `pipewire-pulse`**, which translates it into PipeWire node
parameters. I reproduced this exact path live:

* Loaded `libpipewire-module-protocol-pulse` into the PipeWire daemon
  (the module `pipewire-pulse` runs) and drove it with a real
  `pactl` 17.0 client.
* Created a sink through the Pulse protocol
  (`pactl load-module module-null-sink sink_name=gnome_demo`), set it
  default, then ran the GNOME-equivalent change:

```
$ pactl set-sink-volume gnome_demo 50%
$ pactl get-sink-volume gnome_demo
Volume: front-left: 32768 /  50% / -18.06 dB,  front-right: 32768 /  50% / -18.06 dB
$ pactl set-sink-mute gnome_demo 1 ; pactl get-sink-mute gnome_demo
Mute: yes   (and "no" after unmute)
```

Findings, in the terms the task asks for:

* **Which component receives GNOME's change:** `pipewire-pulse` → the
  **default sink's node `Props` (`channelVolumes`)** — the very same
  parameter `asha-audio/src/pw.rs :: Cmd::SetSinkVolume` writes.
* **What "50%" means:** GNOME/pulse percentages use the **pulse cubic
  scale**: 50% displayed → 0.5³ = 0.125 linear → −18.06 dB. The
  application's Output percent is a **linear** scale
  (`percent_to_linear = percent/100`, `routing.rs:776`): its 50% is
  −6.02 dB. **GNOME's displayed percentage and ASHA Manager's Output
  percentage are not the same scale** — a key source of "two controls
  disagreeing" even when they target the same node.
* **Software vs hardware:** the null sink I probed has **no device
  route** and **no hardware volume** — the write lands as node software
  gain (`pw-dump`: no route/ALSA properties on the node). On real
  hardware, the identical write is mapped by PipeWire/WirePlumber onto
  the **device route's** volume; when that route carries
  hardware-flagged channelVolumes (ACP — the ALSA Card Profile mixer
  path), the change reaches the **hardware mixer element**. This is
  exactly the marker the application's own `VolumeProbe` checks before
  it ever claims hardware mode (`routing.rs :: TargetVolumeCaps`:
  "a device route carried hardware-flagged channelVolumes (the
  hardware-mixer marker)").
* **WirePlumber's role** (from its shipped configuration in this
  sysroot): `scripts/device/state-routes.lua` persists route volumes
  ("a new route is now active, restore the volume and …") — this is
  what restores sink volume across reconnects/reboots on real
  hardware — and `scripts/device/apply-routes.lua` applies
  `channelVolumes` as route Props. `api.alsa.soft-mixer` (a per-node
  rule property) would *force* software volume for an ALSA device; the
  shipped default does not enable it (no rule sets it), so ALSA devices
  with a mixer normally get the hardware path.
* **Mute** works through the same path (verified above).

**Unverified because impossible here:** any statement about a *physical*
mixer element actually moving. No `/dev/snd` ⇒ no ALSA device node can
exist ⇒ no ACP route ⇒ no hardware-flagged channelVolumes. Verifying the
hardware claim needs one command on the target machine:
`pactl set-sink-volume <alsa-sink> 50% && amixer -c <card> cget
name=<volume-control>` showing the mixer value changed — plus
`pw-dump | grep -A5 route` showing `channelVolumes` with the hardware
flag on the active route.

---

## 2. The four architectures

### Option A — GNOME controls the PipeWire sink volume of the physical outputs

GNOME adjusts the default (physical) sink's volume through the normal
desktop stack; hardware output volume is whatever that sink's route
implements (hardware mixer where the device has one, software
otherwise).

1. Technically possible: **yes** — it is the default behaviour of any
   PipeWire desktop.
2. PipeWire supports it: natively (verified live).
3. WirePlumber configuration required: none (route selection +
   volume-restore are stock; `api.alsa.soft-mixer` must stay unset).
4. GNOME controls it without custom UI: **yes** — the system slider.
5. Physical hardware volume at maximum: **no, not guaranteed** — GNOME's
   attenuation lands wherever the sink's route volume lands; with an
   ACP hardware route it *is* the mixer (attenuation in hardware), with
   a soft route it is software. You cannot keep the mixer at maximum
   *and* have GNOME attenuate, under this option.
6. Dual-output routing: **partially** — GNOME sets **one** sink (the
   default). The second physical output is a different sink and is not
   touched. Syncing both from one slider needs help (WirePlumber
   scripting or the application's existing dual-output volume
   controller).
7. Audio quality/SNR: hardware-route attenuation (analog domain) is
   generally better for SNR than digital; software attenuation reduces
   the digital level into the DAC. Note the caveat in §4.
8. Volume synchronisation across outputs: not inherent (see 6).
9. Mute: works (verified pattern).
10. Reconnect: WirePlumber's route-state restore handles it per device.
11. Conflict with ASHA volume: none (different domains).
12. Conflict with the existing Output slider: **yes** — both write the
    same node Props. Whichever applies last wins; the two scales even
    disagree numerically (cubic vs linear).

### Option B — GNOME controls the hardware mixer directly

1. Technically possible: **only through the same path as A** — GNOME
   never touches ALSA directly; it sets the sink volume, and
   PipeWire/WirePlumber map that onto the device route, which uses the
   hardware mixer **when the device's route has one** (ACP). There is
   no GNOME mode that bypasses PipeWire to `amixer`.
2. PipeWire supports it: yes, via the ACP route (this is what a normal
   USB DAC / HDA device does).
3. WirePlumber configuration: stock (device profile = "Pro Audio" would
   *disable* route volume — must not be selected).
4. GNOME without custom UI: yes.
5. Hardware at maximum while GNOME attenuates: **no** — if GNOME
   attenuates *through the mixer*, the mixer is not at maximum. The
   user's table "GNOME controls hardware output volume" and "hardware
   mixer fixed at maximum" are **mutually exclusive as stated**:
   hardware-mixer control *is* variable mixer level. The combination
   that is actually achievable is: GNOME → mixer (variable) with
   software gain at unity — which is exactly Option B minus the
   "maximum mixer" row. (Keeping the mixer at maximum while attenuating
   in software is Options A-with-soft-route / D.)
6. Dual-output: same partial result as A (one default sink).
7. SNR: best case for analog attenuation (fewer quantization steps
   lost) — see §4 for the honest caveat.
8. Synchronisation: not inherent across two sinks.
9. Mute: works.
10. Reconnect: WirePlumber restore.
11. ASHA volume: unaffected.
12. Output slider: conflicts identically to A.

### Option C — GNOME controls a virtual sink exposed by ASHA Manager

The application exposes a virtual (null) sink as the default; GNOME
controls *that* sink; the audio flows through the application's existing
dual-output routing to the physical devices.

1. Possible: yes — the application already creates null sinks and routes
   audio through branches; making the combined sink the default is a
   metadata write.
2. PipeWire: fully supported (null sinks are the native mechanism).
3. WirePlumber: none required (its default-sink logic follows user
   selection).
4. GNOME: yes — it is just a sink in the device list.
5. Hardware at maximum: **yes, trivially** — the virtual sink has no
   hardware; the physical devices' mixers can stay at 100% while GNOME's
   attenuation is applied to the virtual sink's node (software).
6. Dual-output: **yes — this is the strong point**: the application
   already duplicates the virtual sink's monitor to both physical
   targets; one GNOME slider inherently feeds both.
7. SNR: attenuation is digital (software) — see §4.
8. Synchronisation: inherent (one sink feeds both branches).
9. Mute: works through the virtual sink (verified live on a null sink).
10. Reconnect: the application's routing-start re-apply + branch
    verification handle the physical targets; GNOME's chosen sink
    persists.
11. ASHA volume: unaffected.
12. Output slider: conflicts *conceptually* — the virtual sink's volume
    and the branch gain are two separate software stages on the same
    audio (double attenuation risk if both are used).

### Option D — GNOME controls a virtual sink, hardware volume fixed at maximum

The refinement of C that matches the user's table: GNOME's slider is the
single attenuation point (software on the virtual sink), the physical
outputs' hardware mixers are pinned at 100% (the application's hardware
mode can enforce exactly this — set the target nodes' volume to 100 once
and never again), and the ASHA domain stays independent.

1–12: identical to C, with the addition that the application
deliberately pins the target device volumes at unity
(`OutputVolumeController` already knows how to write and verify target
node volume — `apply(100)` in hardware mode) and then *steps aside*.

---

## 3. The interaction with ASHA Manager's Output slider today

Today's `auto` mode writes the **physical target nodes'** volume — the
same Props GNOME writes when the target is GNOME's default sink. The
consequences, concretely:

* If GNOME's default sink **is** a physical target of the dual-output
  router, GNOME's slider and the Output slider fight over one node; the
  last writer wins and the displayed percentages disagree (cubic vs
  linear).
* If GNOME's default sink is something else (e.g. the application's own
  combined sink, when the user selected it), GNOME's volume never
  reaches the physical targets through the branches (per-stream volume
  is per stream; the branch streams' own volume is separate), and the
  Output slider is the only control of the physical outputs.
* The microphone and ASHA domains never interact with any of this.

---

## 4. Digital attenuation, SNR and headroom — the honest version

The requested arrangement ("hardware volume stays at maximum, attenuate
in software") does **not** automatically give better audio quality:

* With the DAC's analog volume at maximum and attenuation done in the
  digital domain, every −6 dB of attenuation discards one bit of
  resolution; at −36 dB (a common listening level) about 6 bits are
  gone. On a 16-bit source that can approach audibility in quiet
  passages on quiet hardware.
* Full-scale digital into a maximum-gain analog stage can also be
  *worse* for noise: the DAC/amp noise floor is at its fixed absolute
  level while the signal is attenuated before it, so SNR degrades
  linearly with attenuation.
* Conversely, attenuating in the *analog* (hardware mixer) domain keeps
  the digital path full-scale and turns the *noise* down with the
  signal — usually the better SNR behaviour — at the cost that the
  mixer itself adds a little distortion at low settings on some
  hardware.
* The correct general rule: keep a healthy digital level and attenuate
  as *late* (as close to analog) as the hardware allows. That argues
  for the hardware route where the device genuinely exposes one — which
  is Option B/A-on-hardware, not the "maximum mixer" arrangement.

Headroom: none of the options change the 0 dBFS ceiling; "software
volume at unity" (Option D) simply removes one attenuation stage.

---

## 5. Recommendation

**Primary: Option D (GNOME owns a virtual sink; the application pins the
physical outputs at unity and steps aside)** — with one important
caveat about the SNR trade-off above, which the user should weigh with
their actual hardware:

* It is the only arrangement where GNOME's single slider **inherently**
  feeds both physical outputs (the dual-output routing is already
  built and verified), mute works, the ASHA and microphone domains stay
  independent, and there is exactly **one** controller — no more
  competing writes.
* It is achievable with the existing code: the virtual sink topology
  already exists (the combiner's sinks + branches); the controller's
  hardware mode can pin the targets at 100% and verify; no WirePlumber
  changes are needed.
* The Output slider then becomes **redundant by design** and should be
  turned into a **read-only indicator** (displaying GNOME's effective
  sink volume via the backend's volume readback — `Cmd::GetSinkVolume`
  already exists) or **disabled in GNOME-native mode** — selected by an
  explicit configuration value (e.g. a new `AUDIO.OUTPUT_VOLUME_MODE =
  gnome` spelling), never silently.

**If the physical hardware really exposes a good mixer route** (verify
on the target machine as described in §1), **Option B is the better
audio path** (analog attenuation), at the cost that GNOME's one slider
still controls only one sink — the second output would need the
application's dual-output controller to mirror the default sink's
volume onto the second target (a small, well-defined addition:
subscribe to the default sink's Props changes and re-apply to target2).
That hybrid is "GNOME is the master, the application is the mirror".

**What not to do:** keep both GNOME and the current Output slider active
over the same nodes (today's `auto` behaviour when the default sink is a
physical target) — that is exactly the competing-controllers situation
the user wants gone.

**On the user's table, one row must change:** "Hardware output volume
variable, controlled by GNOME" and "hardware mixer fixed at maximum"
cannot both hold. Pick one: D keeps the mixer at maximum and attenuates
digitally (simpler, worse SNR at low levels); B makes GNOME the mixer
controller (best SNR, needs the second-output mirroring). The
recommendation above defaults to D for control-flow cleanliness and
leaves B as the quality option once the hardware check passes.

**Nothing was implemented** for this in the repair: per the task, this
is the investigation; the slider was neither removed nor repurposed.
The exact minimal change for D: add the `gnome` mode spelling to
`VolumeMode` (resolve + apply: pin targets at 100, then no-op; GUI:
make the scale read-only and feed it from the sink-volume readback),
plus a documented migration note. Everything else already exists.

---

## 6. Verification matrix for the eventual implementation (on real hardware)

| Check | Method | Status here |
|---|---|---|
| GNOME slider → default sink Props | `pactl set-sink-volume` + `pw-dump` readback | **verified live** (software path, null sink) |
| GNOME 50% = −18.06 dB (cubic scale) | readback output above | **verified live** |
| Mute/unmute through the pulse path | `pactl set-sink-mute` | **verified live** |
| Physical mixer actually moves | `amixer cget` after a GNOME change on an ALSA route | **not possible here — no /dev/snd** |
| Route carries hardware-flagged channelVolumes | `pw-dump` route params | **not possible here** (no device routes in the graph) |
| `api.alsa.soft-mixer` unset by default | shipped WirePlumber config inspection | **verified** (no rule sets it) |
| WirePlumber restores route volumes | `state-routes.lua` source inspection | **verified by code reading** (live device test impossible) |
| Dual-output receives one GNOME slider | requires the virtual-sink arrangement | design-level (not implemented, per scope) |
