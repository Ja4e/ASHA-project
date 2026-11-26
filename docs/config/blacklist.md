# BLACKLIST Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**1 registered setting.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Connector-admission name exclusions; not a radio discovery-off switch.

### `BLACKLIST`

Name substrings rejected by connector admission, e.g. the DFU adapter name. Captured in frozen DeviceNameSettings; does not suppress native discovery/enumeration. Empty list removes name exclusions; an empty-string entry matches every name (legacy). APP.FILTER_DFU is an independent active gate, not an alias. Session reconstruction required.

Case-sensitive substrings rejected by connector admission, captured in frozen `DeviceNameSettings`. Empty list removes these exclusions; an empty-string entry rejects every name (preserved legacy behavior). Session reconstruction required. APP.FILTER_DFU is now an independent active gate, not an alias.

**Default:**

```json
[
  "Example Hearing Aid DFU"
]
```

**Values / validation:** list.

- **Canonical name:** `BLUETOOTH.DISCOVERY.BLACKLIST.NAME_SUBSTRINGS` (CLI `--bluetooth-discovery-blacklist-name-substrings`, ENV `ASHA_BLUETOOTH_DISCOVERY_BLACKLIST_NAME_SUBSTRINGS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--blacklist`
- **Environment:** `ASHA_BLACKLIST`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

## Frozen device-name selection inputs

`DeviceNameSettings` now captures existing `APP.PRIMARY_DEVICES`,
`APP.SECONDARY_DEVICES` and `BLACKLIST` as copied tuples. The manager validates/captures
before component resources, passes immutable names to its scanner and connector, and
the connector also captures inputs on direct construction. The scanner retains its
own tuples. The controller's primary-connected recovery guard already captures its
own primary tuple; a new mocked actual-consumer test verifies its source isolation.
This does not certify the controller's other configuration fields as converted.

Global preflight uses the existing resolver/schema and this typed profile. Direct
inputs must be lists/tuples of strings. No alternate configuration source or new setting
was introduced; all defaults and ENV > CLI > JSON behavior are unchanged. Empty lists
remain authoritative, including `BLACKLIST=[]` overriding the default DFU name entry.
All three keys require **session reconstruction**. Mutating original settings/context
lists no longer changes the existing connector's admission or role-selection policy.

Existing rules are deliberately preserved, rather than silently redesigned:

- Names are case-sensitive substrings, not stable Bluetooth identities or UUIDs.
- Scanner discovery eligibility matches a nonempty primary **or** secondary substring.
- Connector assigns primary when any primary substring matches, otherwise secondary.
  A name matching both stays primary. Direct connector calls retain their historical
  secondary fallback even for names that would not pass scanner discovery filtering.
- The blacklist is checked by connector admission; it does **not** disable radio
  discovery or enumeration and is not claimed as a scanner pre-submission filter.
- Empty strings, duplicates and order are not normalized. Scanner ignores empty match
  strings; connector's historical substring tests do not: an empty primary substring
  matches every name, and an empty blacklist substring rejects every name.
- Dynamic primary-only/secondary-only mode behavior remains separate and unchanged.
  No manual Pair/GATT controls or recovery mutations were added.

`APP.FILTER_DFU` now supplies an independent automatic gate; `APP.PRIORITY_PRIMARY`
remains pending. These name inputs are not aliases for either. Snapshot isolation completes this collection ownership
slice, not all admission/queue/lifecycle algorithm work.


