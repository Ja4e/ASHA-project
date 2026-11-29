---
name: Bug report
about: Something does not behave as documented
labels: bug
---

**What happened**

<!-- A clear description of the problem. -->

**What you expected**

<!-- What the documentation or your expectation said should happen. -->

**How to reproduce**

1.
2.

**Environment**

- OS/distribution and version:
- BlueZ version (`bluetoothd --version`):
- PipeWire or PulseAudio (`pactl --version`):
- asha_manager commit/version:
- Built how (docs/BUILDING.md / other):

**Log excerpt**

```
# Run with APP.DEBUG=true if possible; the log shows every connect
# decision, the pair gate, cooldown and removal decisions.
```

**Checks before filing**

- [ ] The same steps work with `bluetoothctl` on this machine (a broken
      Bluetooth stack is not an asha_manager bug).
- [ ] I read docs/TROUBLESHOOTING.md and the symptom is not listed there.
