# Hardware support and verification status

What is known about running asha_manager on real hardware. A
**single-aid hardware validation** was recorded on 2026-12-18 against
one ASHA hearing aid (device MAC redacted; one USB `hci0` controller,
BlueZ + PipeWire 1.6.12/WirePlumber 0.5.21 on one Linux host): adapter
power cycles, BlueZ daemon restart, reconnect retry, shutdown while OFF
and while a Connect was pending, and PipeWire `STREAMING` with the aid
reporting `AudioStatus OK`. The canonical test configuration was
single-aid (`PRIMARY_ONLY=true`), manual-pairing enabled, and audio
routing/combiner disabled. This is **partial** hardware evidence, not
a broad compatibility claim; the second hearing aid, binaural/combiner
audio, subjective audibility, long-duration hardware soak and adapter
USB removal/recreation remain unverified. Everything in the automated
suite below is verified against the mock BlueZ D-Bus service, a live
isolated PipeWire graph, or Xvfb as labelled.

## Verification gates

The project's development plan defined six hardware gates (H1–H6).
Their status:

| Gate | Content | Status |
| --- | --- | --- |
| H1 | Adapter discovery and pairing against a real BlueZ + radio | **PARTIAL** — discovery, manual pairing and adapter power cycles verified with one aid on one host; no broad adapter/device coverage |
| H2 | GATT connection to a real ASHA hearing aid, volume write | **PARTIAL** — GATT connection/service resolution (45 characteristics, PSM 168) and stream/ACP writes verified with one aid; GUI/ALSA hardware-mixer volume not verified |
| H3 | Audio stream: G.722 frames accepted by a real device | **PARTIAL** — sink reached `STREAMING` and aid reported `AudioStatus OK` (ring occupancy flowed); no subjective listening/bit-exact over-the-air comparison; G.722 bytes remain byte-exact in software |
| H4 | Reconnect/recovery against a real device | **PARTIAL** — OFF/ON after 65 s, rapid OFF/ON cycles, power-off during Connect, BlueZ daemon restart and shutdown verified on one aid; adapter USB remove/recreate and long runs unverified |
| H5 | Two-device (binaural) session with the combiner | **UNVERIFIED** — second aid unavailable; routing/combiner disabled in the tested configuration (combiner verified against live PipeWire only) |
| H6 | Long-running stability with real devices | **UNVERIFIED** — no hardware soak recorded |

No gate may be marked passed without physical-device evidence; partial
evidence is explicitly limited to the single tested aid, host and
configuration. Anyone with ASHA hardware is invited to help close the
remaining gates — see [DEVELOPMENT.md](DEVELOPMENT.md) and the test
harness descriptions in [TESTING.md](TESTING.md).

## What IS verified (software)

- The G.722 codec and ASHA packet construction are **byte-exact**
  against the reference implementation (differential tests).
- The volume trigger byte protocol is byte-exact.
- The BlueZ D-Bus interactions (discovery, connect, pair gate, GATT
  writes, removal, reconnection) are exercised against a mock that
  serves real D-Bus interfaces — protocol-correct at the bus level,
  but not a radio.
- The sink runs against a real (private) PipeWire instance in the
  `pw_live` tests.
- The GUI lifecycle is exercised under Xvfb.

## Expected device classes

ASHA (Audio Streaming for Hearing Aids) devices advertise the ASHA
GATT service (`0000fdf0-…`). The application targets devices that:

- expose the ASHA Read-Only Properties and Audio Control Point
  characteristics per the ASHA specification, and
- advertise a name matching your configured device lists.

Within that class, no specific vendor/model list is claimed — the
single-aid validation above is evidence for that tested setup only,
not a vendor/model compatibility promise. The
[hardware profiles](hardware_profiles.md) page collects what is known
per profile.

## Before you test on real hardware

1. Read [USER_GUIDE.md](USER_GUIDE.md) and set your device names.
2. Verify your adapter and BlueZ with `bluetoothctl` first — the
   manager will not fix a broken Bluetooth stack.
3. Run with `APP.DEBUG=true` and keep the log; the pairing gate, the
   readiness edges, and every connect decision are logged.
4. Expect the first connection to pair; the pair gate is fail-closed.
5. Volume writes that time out are not retried — reconnect and retry.

If you can test with real devices, the project would benefit from
reports on the gates above; open an issue with the log excerpt and the
device model.

## How to validate on real hardware (the remaining runbook)

The initial single-aid power/recovery validation was run on
2026-12-18; the broader items below (ten sink restarts, binaural,
forwarding/combiner and long soak) are still unexecuted and are the
procedure to follow when you have ASHA aids and want to turn an
UNVERIFIED gate above into evidence. Run against the release binary;
keep monotonic timestamps (`journalctl -o short-monotonic`) for every
capture.

1. **Startup (cold after reboot, then warm relaunch).** Record process
   launch, Bluetooth initialization, sink started, sink ready, ASHA
   connected, and the first STREAMING event. Take the first STREAMING
   event — not the sink PID — as the audio-ready point.
2. **Ten consecutive sink restarts.** Kill the sink process; per cycle
   verify the old PID is gone and not a zombie before the new PID
   appears, exactly one sink process exists, the control socket
   answers `PING` from the new process, the PipeWire node appears once
   (`pw-dump`), no duplicate ASHA/GATT profile registration, and audio
   resumes without pausing playback.
3. **Single instance.** Launch a second instance: expect the
   lock-exit path and an undisturbed running session. Close and reopen
   the GUI: one sink PID throughout, audio uninterrupted.
4. **Forwarding hold and readiness.** Across restarts confirm
   HOLD/RELEASE ordering and that the gate releases only on STREAMING
   with a newer generation (events mode).
5. **Binaural session.** Pair both aids; check the left/right side
   resolution in the manager log and each aid's channel in the audio.
   Exercise one-sided loss: the healthy aid must keep streaming.
6. **Reconnect.** Disable/re-enable an aid (or walk out of range):
   verify the reconnect ladder and that audio resumes.
