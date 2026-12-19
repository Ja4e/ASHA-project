# CLI reference

Every command-line argument of `asha-manager`, cross-checked against
the actual parser (`asha-rust/crates/asha-app/src/cli.rs`).

The CLI surface has two layers:

1. **Hand-written application flags** — behaviour flags that exist as
   first-class parser specs (the list below). Many of them are
   shortcuts for registered settings.
2. **Generated per-setting flags** — *every* registered setting
   `SECTION.KEY` automatically gets a flag `--section-key` (lowercase,
   dots become dashes). With 734 registered settings that is the bulk
   of `--help`; each one is documented in
   [CONFIGURATION.md](CONFIGURATION.md) and the
   [wiki section pages](config/README.md).

The authoritative live list is always `asha-manager --help`.

## Argument syntax

| Kind | Syntax | Example |
| --- | --- | --- |
| String / number | `--flag value` or `--flag=value` | `--config config.json` |
| Boolean on | `--flag` | `--use-dbus` |
| Boolean off | `--no-flag` | `--no-gtk-ui` |
| Optional boolean | `--flag` / `--flag=true` / `--flag=false` | `--save-on-apply` |
| List (JSON) | `--flag '["A", "B"]'` | `--app-primary-devices '["LeftAid"]'` |
| List (repeatable shortcut) | repeat the flag | `--primary-device LeftAid --primary-device RightAid` |

**Precedence:** environment variable **>** command-line flag **>**
JSON file **>** built-in default. A flag always wins over the config
file; an `ASHA_*` environment variable wins over the flag.

## Core flags

| Flag | Aliases | Destination | Description |
| --- | --- | --- | --- |
| `--config` | `-c` | `config_file` | Path to the JSON config file. There is **no** automatic pickup of `./config.json`; the default location is `~/.config/asha_manager/config.json`. |
| `--lock-dir` | | `lock_dir` | Directory for the single-instance run lock (default: `/run/user/<uid>/asha_manager`). |
| `--lock-file`, `--lock-state-file`, `--lock-perms`, `--lock-flush-delay`, `--lock-version`, `--lock-pid-threshold` | | `lock_*` | Fine-grained run-lock tuning (see `LOCK.*` settings). |
| `--use-dbus` | | | Use the native D-Bus BlueZ backend (the production path). |
| `--help` | `-h` | | Print the concise common-option help and exit. |
| `--help-advanced` | | | Print the complete option/compatibility flag surface and exit. |

## Behaviour flags (shortcuts for settings)

| Flag | Aliases | Equivalent setting(s) |
| --- | --- | --- |
| `--manual-pairing` | `-mp` historically | `APP.MANUAL_PAIRING` |
| `--enable-bluetooth` | | `APP.ENABLE_BLUETOOTH` |
| `--clean-state` | `-cst` | `APP.CLEAN_STATE` |
| `--reconnect` | `-r` | `APP.SESSION.MODE.RECONNECT` (legacy `APP.RECONNECT`) |
| `--disconnect` | `-d` | the disconnect mode |
| `--pair` | `-p` | the pair mode |
| `--loudness` | `-l` | loudness mode |
| `--primary-only` | `-po` | `APP.PRIMARY_ONLY` |
| `--secondary-only` | | `APP.SECONDARY_ONLY` |
| `--secondary-reconnect` | | `RECONN.SECONDARY_ENABLED` |
| `--connection-delay` | | `DELAY.CONNECTION_ENABLED` |
| `--delay-only-after-both` | | `DELAY.ONLY_AFTER_BOTH` |
| `--audio-combiner` | | `AUDIO.ENABLED` |
| `--gtk-ui` / `--no-gtk-ui` | `-gtk` | `GTK.ENABLED` |
| `--keep-gtk-on-reconnect` | | `GTK.KEEP_ON_RECONNECT` |
| `--packetloss-adjust` | | the packet-loss policy toggle |
| `--pl-reconnect-on-loss`, `--pl-reconnect-loss-count`, `--pl-reconnect-when-maxed-out` | | packet-loss reconnect policy |
| `--remove-on-timeout` | | `APP.REMOVE_ON_TIMEOUT` (direct backend removal on a failed connect attempt; default off) |
| `--primary-device NAME` (repeatable) | | appends to `APP.PRIMARY_DEVICES` |
| `--secondary-device NAME` (repeatable) | | appends to `APP.SECONDARY_DEVICES` |
| `--persist-volumes`, `--persist-latencies` | | volume/latency persistence |
| `--save-on-apply` | | `AUDIO.SAVE_ON_APPLY` |
| `--reset-on-failure`, `--disable-advertisement` | | the corresponding settings |
| `--secondary-max-connections` | | the secondary admission limit |

## Timing / tuning flags

The parser registers flags for every tunable, including (selection):

- audio: `--lat1`, `--lat2`, `--sink1`, `--sink2`, `--target1`,
  `--target2`, `--desc1..3`, `--comb`, `--chan1`, `--chan2`,
  `--monitor-interval`, `--sink-wait-timeout`, `--sink-poll-interval`,
  `--sink-ttl`, `--loopback-volume`, `--pactl-cmd`,
  `--module-null-sink`, `--module-loopback`, `--module-combine-sink`,
  `--channel-map-left`, `--channel-map-right`, `--join-timeout`,
  `--reset-latency-on-reconnect`;
- packet loss: `--pl-threshold`, `--pl-step`, `--pl-max-latency`,
  `--pl-cooldown`, `--pl-history-size`, `--pl-drift-limit`,
  `--pl-spike-threshold`, `--pl-spike-count`, `--pl-reset-on-reconnect`,
  `--pl-affect-sink`;
- sink process protocol (the `pp-` flag family): `--pp-drain-timeout`,
  `--pp-read-timeout`, `--pp-terminate-wait`, `--pp-select-timeout`,
  `--pp-send-sleep`, `--pp-drain-max-lines`, `--pp-max-lines`,
  `--pp-buf-size`, `--pp-close-fds`;
- legacy bluetoothctl pool (the `btp-` flag family): registered for compatibility
  with the retired subprocess backend;
- stream-parser patterns (the `re-` and `parser-` flag families): the ring/line
  markers of the sink's stdout protocol;
- GTK loop: `--gtk-widget-timeout`, `--gtk-poll-interval`,
  `--gtk-restart-timeout`, `--gtk-join-timeout`;
- shutdown timing: `--asha-terminate-wait`, `--asha-post-kill-wait`,
  `--dbus-worker-join-timeout`, `--dbus-pair-timeout`,
  `--bt-ad-join-timeout`, `--async-loop-join-timeout`;
- sink source management (`ASHA_BUILD.*`): `--wrapper-cmd`,
  `--auto-build`, `--auto-setcap`, `--verify-commit`,
  `--allow-mac-replacement`.

Every one of these mirrors a registered setting; the exact meaning,
type, default and allowed range are in
[CONFIGURATION.md](CONFIGURATION.md) and the
[wiki](config/README.md).

## Environment variables

Every setting has the ENV form `ASHA_<SECTION>_<KEY>` (prefix
configurable via `ENV.PREFIX`). Note the one historically confusing
case: the `ASHA.*` section doubles the prefix, so the sink directory
setting `ASHA.TARGET_DIR` is overridden by the environment variable
**`ASHA_ASHA_TARGET_DIR`** (the `ASHA.` section doubles the prefix — a
single `ASHA_` prefix does not address it).

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Clean shutdown (including after `SIGTERM`/`SIGINT`). |
| non-zero | Startup validation failure (`Config error: …`), another instance already running, or an unrecoverable subsystem failure at startup. A recoverable first run with no configured devices and GTK disabled starts normally (the old exit code 3 path was removed). |

First-run defaults: when the default `~/.config/asha_manager/config.json`
is missing, it is created atomically with canonical nested
`APP.SESSION.DEVICES.PRIMARY_DEVICES` / `SECONDARY_DEVICES` keys and
private permissions; an existing or malformed file is never replaced.
Startup diagnostics report the checked path, generation status, next
action, and GTK setup command (`asha-manager --gtk-ui`).

`--manual-pairing` (alias for `--app-manual-pairing` /
`APP.MANUAL_PAIRING`) uses the shared bounded manual-pairing workflow:
one Pair/Connect submission per address per session, actual-connected
confirmation, and fail-closed unknown-outcome handling. The first-run
GUI confirmation uses the same workflow.

## Examples

```bash
# Headless production run on the native D-Bus backend
asha-manager --config ~/.config/asha_manager/config.json --use-dbus --no-gtk-ui

# Two primaries by repeatable shortcut, debug logging
asha-manager --config config.json --use-dbus --primary-device "LeftAid" --primary-device "RightAid" --app-debug

# Point the sink lookup at a specific build directory
ASHA_ASHA_TARGET_DIR=/opt/asha/target/release asha-manager --config config.json --use-dbus

# Run with German translations (registered flag; ASHA_LANGUAGE=de also works)
asha-manager --config config.json --use-dbus --i18n-language de
```
