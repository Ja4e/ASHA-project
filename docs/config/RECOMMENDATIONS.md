# Read Me — Recommendations and Documentation

[Documentation index](../README.md) · [Configuration index](README.md)

This guide explains **what to change first, what to leave alone, and where to find the details**. The individual section pages document all 720 registered settings. These recommendations do not alter any defaults or promise improved radio/audio performance.

## Recommended starting point

1. **Use your installed configuration.** Normally edit `~/.config/asha_manager/config.json`, or select a file with `--config /path/config.json`. Merge small changes rather than replacing your entire setup. The repository's sample file contains personalized choices.
2. **Configure your device names and audio targets.** Review [APP](app.md), [BLACKLIST](blacklist.md) and [AUDIO](audio.md). Device-name matching is discovery policy, not proof of stable Bluetooth identity. Target sink identifiers must exist on your own audio server.
3. **Start with the existing defaults for timing and recovery.** Avoid changing several independent budgets or policies at once. Record one change, restart, and observe its effect before making another.
4. **Keep automatic and manual GATT separate.** [GATT](gatt.md) controls the automatic policy; [GTK](gtk.md) contains the manual controls. Changing one does not automatically reconfigure the other.
5. **Decide what should persist.** Review [PERSIST](persist.md), [AUDIO](audio.md) and [ASHA](asha.md) before relying on values or processes surviving an exit.

For the JSON layout, CLI examples, supported value syntax and precedence, start with the [shared configuration rules](README.md).

## Which GATT resolution mode should I use?

| Choice | When to consider it | Important limits |
| --- | --- | --- |
| `fresh_per_write` | Recommended starting point; it is the default and preserves fresh lookup before every manual GTK write. | Adds object enumeration per write. It does not consume the manual connection cache. |
| `connection_scoped_cache` | Consider when using the native D-Bus backend and you want repeated GTK writes to reuse paths resolved for the current connection. | Requires `BT.USE_DBUS=true`, functioning D-Bus/GLib notifications, and confirmed `Connected` **and** `ServicesResolved`. A missing/invalid entry refuses the write; there is no hidden fresh fallback. |

The key is `GTK.GATT.RESOLUTION_STRATEGY`. **Restart after changing it or the manual UUIDs.** See [GTK configuration](gtk.md) for the complete cache lifecycle, epoch/generation guards, failure handling and configuration names.

- A connection notification alone is not usable-GATT readiness.
- Old asynchronous resolution results cannot populate a new connection generation.
- A cache miss is not a reason to guess another device path. Check readiness and configured UUIDs; a qualifying lifecycle event can repopulate the cache. Otherwise reconnect/restart, or explicitly choose fresh mode and restart.
- A timeout or missing reply means the outcome may be unknown: The remote write may already have occurred. **Do not automatically repeat it.**
- Explicit configured repetitions stop on an unconfirmed result. Repetition count is **not Hertz**.
- The editable GTK value starts from resolved automatic `GATT.VOLUME_VALUE`. The GUI does not perform physical-volume readback; backend confirmation and audible results are different evidence.

## Audio and packet-loss recommendations

- First confirm the real output sink names and channel routing in [AUDIO](audio.md). Do not compensate for a missing or misrouted sink by raising timeouts.
- Latency values are **milliseconds**. Most wait/timeout values elsewhere are **seconds**.
- If the audio combiner is disabled, ordinary GTK latency controls are hidden and the null backend cannot apply latency changes. Manual GATT remains independent.
- [PL](pl.md) adjustment is **disabled by default**. Establish a stable baseline before enabling it. Tune detection, selected sink, step and ceiling deliberately rather than changing all of them together.
- `drift_spike` depends on retained history; a history size of 0 or 1 cannot supply its two-sample comparison. `simple` bypasses those history filters but retains threshold/cooldown gates.
- Loss-triggered reconnect counts qualifying adjustment opportunities, not individual dropped packets or proven physical latency changes.
- Latency Apply/Reset is a supported live path. Ordinary file edits are not live reloads; Reset uses resolved startup values, not factory values or a fresh disk read.

## Connection and recovery recommendations

- `APP.PAIR_TRUST_ALL` (default true) automatically pairs and marks Trusted every device whose advertised name matches your device lists; a nearby device can advertise a matching name. To keep it for your own hardware only, list your devices' MAC addresses in `APP.PAIR_TRUST_MACS` (see `bluetoothctl devices`); other matching devices still connect but are not paired or trusted. Or set it to false once your devices are paired: No automatic Pair and no Trusted=true, with connection otherwise unchanged. See [APP](app.md).
- Keep `CONTROLLER.RESTART_ENABLED` and `CONTROLLER.OFF_ON_EXIT` off unless you explicitly want **Bluetooth-wide** effects. These defaults are both false. Rfkill changes can affect other applications and devices; they do not override hardware hard blocks.
- Controller recovery is guarded by primary failure count and absence of a connected primary. Secondary failures are not a reason to cycle the controller through this policy. See [CONTROLLER](controller.md).
- Avoid enabling both primary-only and secondary-only flags. Existing initialization applies secondary-only last when both are true; it is not a combined preference policy.
- A secondary cap of zero removes only the secondary-specific cap. The global device cap still applies. In single-device mode, its separate configured cap is used instead.
- Leave device removal on failed connection disabled unless you intentionally accept its destructive effect on BlueZ device/bond state. Removal is not equivalent to disconnecting.
- Secondary growing reconnect delay is **multiplicative and capped**, not additive. Review [RECONN](reconn.md) before tuning retries and backoff.
- Manual Pair performs one request after its configured initial delay. It does not automatically remove devices, repeat uncertain pairing, or take over the default agent. See [MANUAL_PAIR](manual_pair.md).
- If native Agent1 mode is enabled, registration must succeed before startup continues. The legacy proceed-on-failure key cannot bypass that barrier.

## Persistence and shutdown: Choose deliberately

| Control | What it governs | What it does not guarantee |
| --- | --- | --- |
| `PERSIST.LATENCIES_ENABLED` | Existing latency save/restoration paths | That every source overrides ENV/CLI or that invalid saved values are restored |
| `PERSIST.VOLUMES_ENABLED` | Remembered per-device volume persistence | Physical-volume readback or prohibition of manual writes |
| `AUDIO.SAVE_ON_APPLY` | Save requests after changed combiner latency | A transaction spanning audio, session state and JSON |
| `APP.SAVE_CONFIG_COOLDOWN` | Throttling of recurring automatic JSON saves | A timer-queued flush of every suppressed change |
| `ASHA.PERSIST_ON_EXIT` | Intentional ASHA child survival on terminal application exit; default false | JSON persistence, a leaked-reader exemption or quiescent final state |
| `LOCK.REMOVE_ON_EXIT` | Lock/state-file cleanup subject to release policy | Whether a file's existence means a lock is currently held |

Explicit Apply/Reset and final saves have different throttling rules from recurring automatic saves, and persistence gates still apply. The final-shutdown save can race late producers (**known F3 limitation**). Bounded reader joins and nonwaiting executor shutdown do not prove quiescence. No global shutdown timeout or write barrier was added by these configuration changes.

## Internal settings: Usually leave these alone

- **Protocol names, command verbs and markers:** [BTP](btp.md), [BT](bt.md), [DBUS](dbus.md), [REGEX](regex.md) and [PARSER](parser.md) must match their external services/output. A syntactically valid custom value can still break behavior.
- **Subprocess settings:** [PP](pp.md) and [CMD](cmd.md) have their own budgets and buffers. They are not substitutes for operation-specific D-Bus or manual GATT timeouts.
- **Build and capabilities:** [ASHA_BUILD](asha_build.md), [ASHA](asha.md) and [CLEANUP](cleanup.md) can execute tools or target processes. Use trusted source repositories and narrowly scoped executable/process names.
- **Reserved settings:** entries labeled RESERVED/UNWIRED, STORED ONLY or IGNORED COMPATIBILITY KEY are not functioning tuning controls. A similar name does not establish an alias. [PROCESS](process.md) holds two user-approved compatibility names for existing wait budgets (`SCAN_WAIT_TIMEOUT`, `FORCE_KILL_TIMEOUT`) and two reserved reap controls (`REAP_MAX_ITER`, `REAP_SLEEP`); it is not an active replacement cleanup policy.
- **Diagnostics:** start with [LOG](log.md), [ENV](env.md) and [SNAP](snap.md). Trace verbosity does not change operation success, timing guarantees or retry semantics.

## Troubleshooting by symptom

| Symptom | Check first | Avoid |
| --- | --- | --- |
| An edited setting appears ignored | Selected installed file, ENV > CLI > JSON > DEFAULTS (CLI > ENV with `ENV.CLI_OVER_ENV`), aliases, restart requirement, and whether the entry is inactive | Editing factory Python defaults to bypass an active override |
| GTK GATT reports cache unavailable | Native backend, readiness properties, manual UUIDs, recent disconnect/restart/object changes | Guessing paths or silently bypassing cache mode |
| A write times out or has no reply | Whether submission occurred and how the result was classified | Assuming nothing happened and automatically repeating the write |
| GTK latency controls are absent | Whether the real audio combiner is enabled/supported | Treating this as a GATT failure |
| Connection succeeds but audio is absent | Correct server sink targets/routing, ASHA process state and service readiness | Treating `Connected=true` as proof of usable audio |
| A device is not selected | Configured name filters, blacklist, role-only flags and global/secondary capacity | Treating a same-name device or a changed address as established identity |
| Bluetooth-wide recovery does not occur | Opt-in recovery flag, completed primary failures, primary-connected guards and rfkill availability | Assuming secondary failures trigger recovery or trying to override a hard block |
| Values or processes survive/vanish unexpectedly | Separate save/restore, lock-file cleanup, disconnect and child-persistence settings | Treating all persistence controls as one switch |

## Repository documentation map

These files live in the **application repository**; paths are shown as code relative to the repository root.

| Repository path | Subject |
| --- | --- |
| `README.md` | Repository front page: Requirements, quick start, layout, tests |
| `CONFIGURATION.md` | Configuration precedence, aliases, persistence, budgets and known limitations |
| `asha-rust/crates/asha-config/src/registry.json` | Annotated factory defaults and per-setting explanations |
| the Rust workspace tests (`asha-rust/crates/*/tests/`) | Automated test suite (unit tests, `test_*.py`) and every other test-related folder below |
| tests/integration/ (retired at stage C2 with the native-dbus runners), the retired Python smoke suite (removed at stage C4) | Integration and smoke harnesses (private D-Bus daemon, fake BlueZ); not proof of current physical-radio success |
| the retired Python probes (removed at stage C4) | On-machine D-Bus probes and the live GATT write check; run manually |
| the retained validation tooling (`tools/doc_check.py`, `asha-rust/scripts/extract_registry.py --verify`) | Configurability matrix, literal audits and `doc_sync.py`; retained evidence |

## Verification and evidence limits

Documentation changes do not imply the application was launched or tested against real devices. The most recent full automated-suite result was **12,657 passed and 23 skipped**; every one of those tests mocks Bluetooth, D-Bus and audio.

For a mock/unit test run from the application root:

```bash
PYTHONDONTWRITEBYTECODE=1 python -B -m pytest asha_manager/tests -q -p no:cacheprovider
```

Do not run integration/radio harnesses solely because they are listed here. Their prerequisites, side effects and authorization must be assessed separately. Local timeout, cancellation and backend confirmation do not establish an over-the-air result.

## Keeping these pages current

`doc_check.py` in this folder checks every Markdown file in the project against the code. Run it from the application root:

```bash
python -B tools/doc_check.py # report anything stale; exit 1 if found
python -B tools/doc_check.py --fix # also apply the safe automatic fixes
python -B tools/doc_check.py --run-tests --fix # run the full suite and record its result
```

It runs `example_config.py --check` (doc_sync and literal_audit were
retired at stage C4 with the Python package they read, and the Python
It then checks the hand-written text: Every setting name, CLI flag, `ASHA_*` name and file path must exist, and every link and anchor must resolve. Wired settings must not carry a RESERVED/UNWIRED label, and inactive settings must. Status and default claims in prose must match the code, and every recorded test result must agree.

`--fix` changes only the mechanical cases. It removes a stale inactive label from a wired setting, and it rewrites recorded test results after a passing run. Everything else is reported with file and line for a manual edit. The unit suite runs its quick form. `doc_check.py` is a maintenance tool living in `tools/`.

