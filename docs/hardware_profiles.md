# Hardware-matched configuration profiles

Optional (`HARDWARE_PROFILES.ENABLED`, off by default). When on, the application reads the machine's Wi-Fi and USB Bluetooth hardware from Linux sysfs, matches it
against profile definitions kept in a separate file, and applies the matching profile's settings **below** the user's own configuration.

    ENV  >  CLI  >  the user's JSON file  >  hardware profile  >  registry defaults

The profile is a tier of its own in `ConfigLoader` (`profile_data`), consulted only when ENV, CLI and the user's JSON supplied nothing for a key. Source is never
inferred by comparing a value with its default: an explicit `false`, `0`, `""` or `[]` in the user's file is a user value and wins; a JSON `null` counts as not set.
Settings merge per key (a profile that sets `ASHA_CONTROL.RESTART_AFTER_STOP` does not replace the rest of `ASHA_CONTROL`). Defaults and the source dictionaries are never mutated.
The stage runs inside `Bootstrap._load_config`, before any subsystem reads a setting. The application configuration file is never written to store profile data.

## Settings
| Key | Default | Meaning |
|---|---|---|
| `HARDWARE_PROFILES.ENABLED` | `false` | Off: no sysfs scan, no profile file read or created. |
| `HARDWARE_PROFILES.CONFIG_PATH` | `""` | Empty: `hardware_profiles.json` beside the application config file (`APP.CONFIG_PATH`, normally `~/.config/asha_manager/`). `~` expands; a relative path is relative to that directory, never the working directory. |
| `HARDWARE_PROFILES.CACHE_ENABLED` | `true` | Keep the discovered inventory in a validated cache (see below). `false`: fresh discovery every time, cache neither read nor written. Only relevant when `ENABLED` is true and a profile is defined. |
| `HARDWARE_PROFILES.CACHE_PATH` | `""` | Empty: `hardware_inventory_cache.json` beside the application config file. Same resolution rules as `CONFIG_PATH`. Missing parent directories are created on write. |

These four keys, `APP.CONFIG_PATH`, `APP.CONFIG_ENCODING` and every `ENV.*` key locate or select configuration sources and cannot be set by a profile (validation rejects them;
the loader also ignores them in the profile tier). The profile file is read with `APP.CONFIG_ENCODING`.

## File format
```json
{"profiles": {"my_profile": {
   "priority": 0,
   "match_any": [
     {"wifi": {"bus": "pci", "vendor": "8086", "device": "7e40", "subsystem_vendor": "8086", "subsystem_device": "0094"},
      "bluetooth": {"bus": "usb", "vendor": "8087", "device": "0033"}},
     {"wifi": {"vendor": "8086", "device": "2725"}, "bluetooth": {"vendor": "8087", "device": "0033"}}],
   "settings": {"ASHA_CONTROL": {"RESTART_AFTER_STOP": true}}}}}
```
The IDs are illustrative, not verified variants of any product. Profile names: letters, digits, `_ . -`, at most 64. `priority`: integer -1000..1000, default 0.
`settings` uses the ordinary nested configuration layout, registered or canonical spellings.

* **`wifi`** fields: `bus` (`pci`), `vendor`, `device`, `subsystem_vendor`, `subsystem_device`, `revision`, `class`.
* **`bluetooth`** fields: `bus` (`usb`), `vendor`, `device`, `bcd_device`.
* IDs are hex **strings** (optional `0x`, any case, 1 to 4 digits; revision 2; class 6), normalized before comparison. Numbers are rejected: `8086` as a JSON number is ambiguous.
* A side must name at least one identifier besides `bus`; an empty side would match any device and is an error. Omitted fields impose nothing; specified fields must match, and an observation that is missing never satisfies one.
* Manufacturer and product names and device paths (`0000:00:14.3`, `3-10`) are never used: they change with firmware, language, slot and port.
* Every problem in a file is reported together, with its location (`profiles.name.match_any[1].wifi.vendor: ...`). Unknown fields and unknown or contradictory setting names are errors, as are values the registry schema rejects (checked without ENV/CLI, so the environment cannot hide or cause a profile error).

## Matching and selection
`match_any` lists alternative complete hardware combinations; a profile activates once if any entry matches. All entries share the profile's `settings`.

* **Discovery** (`asha-rust/crates/asha-hardware/src/sysfs.rs` since the C4 retirement of the Python package; sysfs only, no `lsusb`/`lspci`): PCI Wi-Fi = has an `ieee80211` entry, or class `0x0280xx`, or a known Wi-Fi driver. Ethernet (`0x0200`) is not Wi-Fi. USB Bluetooth = interface class `e0/01/01`, or a Bluetooth driver bound to an interface, or the same triplet on the device when it has no interfaces. USB Wi-Fi/SDIO adapters are not discovered. Driver lists are hints, not exhaustive. Unreadable files, dangling links and devices that vanish mid-scan are skipped. sysfs is scanned once per process and only when a profile file defines at least one profile.
* **Pairing policy (conservative):** sysfs cannot prove a Wi-Fi PCI function and a USB Bluetooth device are the same physical adapter. On common combo modules the Wi-Fi function is on the PCI bus and the Bluetooth function is a USB device behind a separate xHCI controller; they share only the host bridge, which proves nothing, and no kernel attribute documents a cross-link. So: an entry naming both sides matches only when **exactly one** device satisfies each side. Several candidates on either side make it ambiguous: the entry is skipped with a diagnostic, never guessed. An entry naming one side needs no pairing. `physical_relation()` reports `ancestor` only when one device sits below the other in the device tree, otherwise `unverified`; it is logged, never used to match. This was reasoned from the sysfs layout and tested on synthetic trees, **not verified on real hardware**.
* **Several profiles match:** the unique highest `priority` wins. A tie at the top applies nothing and logs a warning (give them distinct priorities). Profiles are never merged. JSON order and sysfs enumeration order never matter.

## Hardware inventory cache
`asha-rust/crates/asha-hardware/src/cache.rs`. The cache stores the **inventory** discovery produced, never the selected profile; the unchanged matching code in `profiles.py` runs on whatever inventory the cache layer returns, so caching cannot change which profile a given hardware inventory selects (tested for unique, priority, ambiguous, missing, Ethernet-vs-Wi-Fi, Bluetooth and paired cases).

**File (schema 1, JSON, strict):** `schema`, `created` (informational only), `sysfs_root`, `inventory` (`wifi` and `bluetooth` device records: bus, identifiers, bound driver, detection evidence, sysfs path, resolved path, ancestors, firmware node) and `evidence` (for every `bus/pci/devices` and `bus/usb/devices` entry, relevant or not, the exact inputs discovery classifies from: vendor, device, class, bound driver, `ieee80211` for PCI; vendor, device, interface entries with class triplets and drivers, device class triplet for USB). Unknown or missing fields, wrong types, a path outside the bus directories or a file over 4 MiB reject the whole file.

**Validation on every start (a cache is never trusted by path or time):** `sysfs_root` must match; the set of PCI and USB entries must equal the recorded set; every entry's classification inputs are re-read and must equal the recorded ones; every cached device is rebuilt from sysfs and must be identical in every field; and the cached inventory must equal what its own evidence classifies as Wi-Fi/Bluetooth. Any difference means fresh discovery and a rewritten cache. Timestamps play no part.

**Invalidation causes (all covered by tests):** device removed or added (relevant or not), vendor/product id changed, PCI subsystem or revision changed, USB bcdDevice or interface entries/class/driver changed, class changed, driver binding changed, device replaced at an existing path, device directory gone, device moved in the device tree, schema version changed, malformed/incomplete/oversized file, unsupported fields, a cache built for another sysfs root.

**Safe operation:** writes go to a temporary file in the cache directory, are flushed to disk and renamed over the cache (readers never see a partial file); the cache directory is locked with `flock` (non-blocking: if another process holds it, this one does not wait and does not write); an unchanged inventory is not rewritten (a hit never writes); a cache that cannot be read or written (permissions, full disk, missing directory that cannot be created) is a warning and start-up continues with the fresh inventory; if sysfs changes while it is being scanned the result is used but not cached.

**Diagnostics (logged, warnings also on stderr):** `hardware inventory cache hit`, `created`, `refreshed` (a stale cache was rejected with the reason and rebuilt: `status=invalidated`), or a warning that it was unavailable (read/write failure or malformed file) with the reason.

**What a hit saves, honestly:** validation re-reads the classification inputs of every PCI/USB entry, so a hit does not skip sysfs reads; it skips the classification, the reading of subsystem/revision/path data for irrelevant devices, and device-record construction. That is the price of never trusting stale data. No timing benefit has been measured. Not covered: real hardware, network filesystems for the cache directory.

## Failure policy
* Missing file: with `ENABLED`, an inert `{"profiles": {}}` is created (parents too, never overwriting, never an active example); if the filesystem refuses, a warning is printed and start-up continues.
* No profiles, or none matches: nothing changes (logged).
* Unreadable file, malformed JSON, or invalid definitions: configuration error, exit like any other (`Config error: ...`). If a profile is active and the merged configuration then fails validation, a note names the profile.

## Logging
Start-up logs: the selected profile and file (or that none matched), skipped ambiguous entries with candidate counts, the pairing relation, and rejected ties. Warnings also go to stderr. Whole configurations are not logged.

## Tests
`asha-rust/crates/asha-hardware/tests/hardware_tests.rs` (cache, invalidation, selection equivalence, start-up integration; synthetic sysfs trees, schema, matching, selection, file handling, precedence through the loader). The retired Python tests covered the same behaviors before C4. Not covered: real hardware.
