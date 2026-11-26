---
name: Hardware test report
about: Report results with real ASHA hearing aids (gates H1-H6)
labels: hardware-evidence
---

> No over-the-air verification is recorded for this project yet — the
> automated suite is entirely mock-based (docs/HARDWARE_SUPPORT.md).
> Reports from people with real devices are the only way that changes.
> Thank you.

**Hardware**

- Hearing aid make/model (left/right if different):
- Bluetooth adapter (USB id / built-in):
- BlueZ version:

**Gate(s) exercised**

<!-- See docs/HARDWARE_SUPPORT.md for the gate definitions. -->
- [ ] H1 discovery + pairing with a real adapter
- [ ] H2 GATT connection + volume write
- [ ] H3 audio stream (G.722) accepted
- [ ] H4 reconnect/recovery
- [ ] H5 two-device session with the combiner
- [ ] H6 long-running stability

**Result per gate**

| Gate | Outcome | Notes |
| --- | --- | --- |
| | worked / partial / failed | |

**Log excerpt** (run with `APP.DEBUG=true`)

```
```

**Config used** (redact device names if you prefer)

```json
```
