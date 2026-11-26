# ASHA sink startup volume

`ASHA.STARTUP_VOLUME_ENABLED` and `ASHA.STARTUP_VOLUME_VALUE` control the `--volume` argument the manager gives the `asha_pipewire_sink` process when it creates it (`AshaProcessManager.start`, the only place the sink is launched; restarts and relaunches go through it). Full descriptions are in the [configuration reference](config/asha.md).

## What the sink actually accepts
Verified against the vendored sink source (`native/asha_pipewire_sink/asha/Config.cxx`): `--volume` is read with `std::stoi` and **rejected** outside **-128..0** (default -64). Consequences:

* the value is passed as a **decimal** integer; a hexadecimal token such as `0xC0` would be misread (`stoi` stops at the `x`);
* the configured hexadecimal value is one ASHA volume byte in the sink's own signed 8-bit two's-complement encoding: `0x80` = -128 (quietest), `0xC0` = -64, `0xFF` = -1, `0x00` = 0 (loudest). `0xC0` is passed as `--volume -64`;
* `0x01`..`0x7F` would be positive, which the sink rejects, so they are configuration errors. Nothing is clamped.

The previous launch argument was `--volume -64` (from `ASHA.SINK_VOLUME`, default -64), so the default `0xC0` keeps the behavior unchanged. (A `--volume 64` literal does not exist in the code; `0x40` would be an invalid value.)

## Examples
```json
{ "ASHA": { "STARTUP_VOLUME_VALUE": "0x9C" } }
```
launches the sink with `--volume -100`.

```json
{ "ASHA": { "STARTUP_VOLUME_ENABLED": false } }
```
adds no `--volume` from configuration; the sink starts with its own default (-64).

Command line: `--asha-startup-volume-value 0xE0`, `--no-asha-startup-volume-enabled`. Environment: `ASHA_ASHA_STARTUP_VOLUME_VALUE=0xE0`.

## Rules
* Accepted spellings: `0xC0`, `0XC0`, `0xc0`, `C0` (1-2 hex digits, optional `0x`); surrounding whitespace is ignored. Numbers, booleans, negative or longer values are errors naming `ASHA.STARTUP_VOLUME_VALUE`.
* `ASHA.SINK_VOLUME` (decimal, unchanged) still works: it is used only when `ASHA.STARTUP_VOLUME_VALUE` is not set in any source (environment, command line, user file, hardware profile). When both are set the hexadecimal setting wins.
* Disabled: no configured `--volume`. An explicit `--volume` in `ASHA.ARGS`/`ASHA.EXTRA_ARGS` and a volume requested through the GTK GATT volume entry (which feeds later launches) are separate features and still apply.
* Not touched: GATT volume writes (`GATT.VOLUME_*`), per-device volumes, `ASHA_CONTROL.VOLUME`, the volume of an already-running sink, HOLD/RELEASE and recovery.
* All settings need a session restart.

Tests: the Python startup-volume test was removed with the test tree at stage C4;
the setting stays registered and schema-validated in the Rust registry
(asha-config integrity tests). End-to-end volume assertions now belong to the
hardware gates (H-series), which are not run in this environment.
