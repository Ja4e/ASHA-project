# Security policy

## Scope

asha_manager runs as your normal desktop user. In scope: anything in
this repository — the manager, the sink, the GUI, the build tooling,
the test harnesses. Out of scope: your Bluetooth stack, PipeWire, or
distribution packages.

## Known security-relevant behaviour (design, not vulnerabilities)

- `APP.PAIR_TRUST_ALL` (default **on**) automatically pairs and trusts
  any device whose advertised name matches your configured device
  lists, and Bluetooth names can be spoofed. Limit exposure by listing
  your devices' MAC addresses in `APP.PAIR_TRUST_MACS`, or set it to
  `false` once your devices are paired.
- The optional `APP.ENABLE_BLUETOOTH` startup helper may invoke
  `sudo` (only after a permission error) to power the adapter.
- The manager talks to the D-Bus system bus like any BlueZ client; it
  does not listen on any network socket. The sink's control channel is
  local to the process pair.

## Reporting a vulnerability

Please report privately to the repository maintainers (use the
GitHub "Report a vulnerability" private security advisory if the
repository has it enabled; otherwise open a private channel with a
maintainer). Include reproduction steps and affected commits. Do not
open a public issue for security reports.

You should receive an acknowledgement within a week. This project is
maintained by volunteers; there is no SLA, no bug-bounty, and no
promise of patched releases on a fixed schedule.

## Disclosure

Fixed vulnerabilities will be documented in
[CHANGELOG.md](CHANGELOG.md) once a fix is available.
