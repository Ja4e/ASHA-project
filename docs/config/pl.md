# PL Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**17 registered settings.** Frozen `PacketLossSettings`; session reconstruction
required for changes. Reconnect/history reset does not refresh configuration.
See workspace `CONFIGURATION.md` for complete domains, sample isolation and the
remaining algorithm limitations. Adjustment/reconnect opportunities are not proof
of physically applied latency changes. Existing defaults are unchanged.

`drift_spike` requires history >=2. `simple` supports zero retained history.
Cooldown wrapper domains are validated before a single sample for the operational
profile. Spike count 0 preserves drift-only filtering; values above 3 are rejected.
Integer counts reject fractional values. Caller sample dictionaries are copied.

### `PL.ENABLED`

True feeds packet-loss adjustment policy; False disables automatic loss-driven adjustment. Does not enable/disable manual latency edits.

**Default:** `false`

**Values / validation:** True / False.

- **Canonical name:** `AUDIO.PACKET_LOSS.ENABLED` (CLI `--audio-packet-loss-enabled`, ENV `ASHA_AUDIO_PACKET_LOSS_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.enabled`
- **CLI:** `--pl-enabled`
- **Environment:** `ASHA_PL_ENABLED` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.THRESHOLD`

Qualifying loss-event count before an adjustment opportunity, subject to cooldown. Counts samples/events, not raw dropped packets.

**Default:** `3`

**Values / validation:** integer; minimum 1; maximum 100.

- **Canonical name:** `AUDIO.PACKET_LOSS.THRESHOLD` (CLI `--audio-packet-loss-threshold`, ENV `ASHA_AUDIO_PACKET_LOSS_THRESHOLD`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.threshold`
- **CLI:** `--pl-threshold`
- **Environment:** `ASHA_PL_THRESHOLD` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.STEP`

Milliseconds added to each selected sink latency at a qualifying adjustment, capped by MAX_LATENCY.

**Default:** `5`

**Values / validation:** integer; minimum 1; maximum 500.

- **Canonical name:** `AUDIO.PACKET_LOSS.STEP` (CLI `--audio-packet-loss-step`, ENV `ASHA_AUDIO_PACKET_LOSS_STEP`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.step`
- **CLI:** `--pl-step`
- **Environment:** `ASHA_PL_STEP` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.MAX_LATENCY`

Millisecond ceiling for automatic upward adjustment; not a universal ceiling replacing GTK's latency range.

**Default:** `200`

**Values / validation:** integer; minimum 0; maximum 500.

- **Canonical name:** `AUDIO.PACKET_LOSS.MAX_LATENCY` (CLI `--audio-packet-loss-max-latency`, ENV `ASHA_AUDIO_PACKET_LOSS_MAX_LATENCY`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.max_latency`
- **CLI:** `--pl-max-latency`
- **Environment:** `ASHA_PL_MAX_LATENCY` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.RESET_ON_RECONNECT`

True permits resetting the adjuster's loss history/state after reconnect when it has adjusted; False keeps that history. Distinct from AUDIO.RESET_LATENCY_ON_RECONNECT.

**Default:** `true`

**Values / validation:** True / False.

- **Canonical name:** `AUDIO.PACKET_LOSS.RESET_ON_RECONNECT` (CLI `--audio-packet-loss-reset-on-reconnect`, ENV `ASHA_AUDIO_PACKET_LOSS_RESET_ON_RECONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.reset_on_reconnect`
- **CLI:** `--pl-reset-on-reconnect`
- **Environment:** `ASHA_PL_RESET_ON_RECONNECT` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.AFFECT_SINK`

'asha' adjusts LAT1; 'bt' adjusts LAT2; 'both' adjusts both. Audio combiner must support applying the result.

**Default:** `"asha"`

**Values / validation:** string; choices 'asha', 'bt', 'both'.

- **Canonical name:** `AUDIO.PACKET_LOSS.AFFECT_SINK` (CLI `--audio-packet-loss-affect-sink`, ENV `ASHA_AUDIO_PACKET_LOSS_AFFECT_SINK`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.affect_sink`
- **CLI:** `--pl-affect-sink`
- **Environment:** `ASHA_PL_AFFECT_SINK` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.COOLDOWN`

Minimum seconds between qualifying adjustment opportunities; numeric wrapper sampled for the adjuster. Not a connection retry interval.

**Default:** `"random:2.0,4.0"`

**Values / validation:** number; minimum 0.0; maximum 300.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `AUDIO.PACKET_LOSS.COOLDOWN` (CLI `--audio-packet-loss-cooldown`, ENV `ASHA_AUDIO_PACKET_LOSS_COOLDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.cooldown`
- **CLI:** `--pl-cooldown`
- **Environment:** `ASHA_PL_COOLDOWN` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.HISTORY_SIZE`

Number of samples retained per ring-drop/adapter-drop/silence history. Simple mode permits 0 (no retained history); drift_spike requires at least 2 and rejects smaller capacities before startup. Histories are capacity, not an averaging window.

**Default:** `50`

**Values / validation:** nonnegative platform-sized integer; drift_spike minimum 2.

- **Canonical name:** `AUDIO.PACKET_LOSS.HISTORY_SIZE` (CLI `--audio-packet-loss-history-size`, ENV `ASHA_AUDIO_PACKET_LOSS_HISTORY_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.history_size`
- **CLI:** `--pl-history-size`
- **Environment:** `ASHA_PL_HISTORY_SIZE` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.DETECTION_MODE`

'simple' accepts positive aggregate loss deltas without drift/spike filtering; 'drift_spike' requires history, drift and simultaneous spike-channel tests. Both retain threshold/cooldown gates.

**Default:** `"drift_spike"`

**Values / validation:** string; choices 'simple', 'drift_spike'.

- **Canonical name:** `AUDIO.PACKET_LOSS.DETECTION_MODE` (CLI `--audio-packet-loss-detection-mode`, ENV `ASHA_AUDIO_PACKET_LOSS_DETECTION_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.detection_mode`
- **CLI:** `--pl-detection-mode`
- **Environment:** `ASHA_PL_DETECTION_MODE` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.DRIFT_LIMIT`

Counter-delta threshold: drift_spike rejects a sample if all three absolute history deltas are below this value. Counts, not percentages.

**Default:** `6`

**Values / validation:** finite nonnegative counter delta; fractional values supported.

- **Canonical name:** `AUDIO.PACKET_LOSS.DRIFT_LIMIT` (CLI `--audio-packet-loss-drift-limit`, ENV `ASHA_AUDIO_PACKET_LOSS_DRIFT_LIMIT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.drift_limit`
- **CLI:** `--pl-drift-limit`
- **Environment:** `ASHA_PL_DRIFT_LIMIT` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.SPIKE_THRESHOLD`

In drift_spike mode, a channel's counter delta must be strictly greater than this count to be a spike.

**Default:** `20`

**Values / validation:** finite nonnegative counter delta; fractional values supported.

- **Canonical name:** `AUDIO.PACKET_LOSS.SPIKE_THRESHOLD` (CLI `--audio-packet-loss-spike-threshold`, ENV `ASHA_AUDIO_PACKET_LOSS_SPIKE_THRESHOLD`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.spike_threshold`
- **CLI:** `--pl-spike-threshold`
- **Environment:** `ASHA_PL_SPIKE_THRESHOLD` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.SPIKE_COUNT`

Minimum number of three channels exceeding SPIKE_THRESHOLD in one comparison. Zero disables the spike-channel requirement, retaining the drift/aggregate gates. Not consecutive time samples.

**Default:** `2`

**Values / validation:** integer in 0..3.

- **Canonical name:** `AUDIO.PACKET_LOSS.SPIKE_COUNT` (CLI `--audio-packet-loss-spike-count`, ENV `ASHA_AUDIO_PACKET_LOSS_SPIKE_COUNT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.spike_count`
- **CLI:** `--pl-spike-count`
- **Environment:** `ASHA_PL_SPIKE_COUNT` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.RECONNECT_ON_LOSS`

True enables reconnect consideration from qualifying adjustment counts or the maxed-out policy; False disables both reconnect-on-loss branches.

**Default:** `false`

**Values / validation:** True / False.

- **Canonical name:** `AUDIO.PACKET_LOSS.RECONNECT_ON_LOSS` (CLI `--audio-packet-loss-reconnect-on-loss`, ENV `ASHA_AUDIO_PACKET_LOSS_RECONNECT_ON_LOSS`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.reconnect_on_loss`
- **CLI:** `--pl-reconnect-on-loss`
- **Environment:** `ASHA_PL_RECONNECT_ON_LOSS` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.RECONNECT_LOSS_COUNT`

Qualifying adjustment-opportunity count triggering reconnect consideration. Not individual packets, nor a count of confirmed physical latency changes.

**Default:** `3`

**Values / validation:** positive platform-sized integer.

- **Canonical name:** `AUDIO.PACKET_LOSS.RECONNECT_LOSS_COUNT` (CLI `--audio-packet-loss-reconnect-loss-count`, ENV `ASHA_AUDIO_PACKET_LOSS_RECONNECT_LOSS_COUNT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.reconnect_loss_count`
- **CLI:** `--pl-reconnect-loss-count`
- **Environment:** `ASHA_PL_RECONNECT_LOSS_COUNT` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.SUSTAINED_LOSS_SECONDS`

Seconds of uninterrupted packet loss (every stats sample reports new ring or adapter drops) after which the ASHA sink is restarted. This is a trigger of its own: it does not depend on RECONNECT_ON_LOSS. Short spikes never reach it and keep using the latency adjustment; idle silence is not loss. 0 disables it.

placeholder

**Default:** `5.0`

**Values / validation:** number; minimum 0.0; maximum 86400.0.

- **Canonical name:** `AUDIO.PACKET_LOSS.SUSTAINED_LOSS_SECONDS` (CLI `--audio-packet-loss-sustained-loss-seconds`, ENV `ASHA_AUDIO_PACKET_LOSS_SUSTAINED_LOSS_SECONDS`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.sustained_loss_seconds`
- **CLI:** `--pl-sustained-loss-seconds`
- **Environment:** `ASHA_PL_SUSTAINED_LOSS_SECONDS` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.RECONNECT_WHEN_MAXED_OUT`

True also permits reconnect when a selected latency has reached its ceiling, but only when RECONNECT_ON_LOSS is enabled; False leaves the count policy alone.

**Default:** `false`

**Values / validation:** True / False.

- **Canonical name:** `AUDIO.PACKET_LOSS.RECONNECT_WHEN_MAXED_OUT` (CLI `--audio-packet-loss-reconnect-when-maxed-out`, ENV `ASHA_AUDIO_PACKET_LOSS_RECONNECT_WHEN_MAXED_OUT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.reconnect_when_maxed_out`
- **CLI:** `--pl-reconnect-when-maxed-out`
- **Environment:** `ASHA_PL_RECONNECT_WHEN_MAXED_OUT` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `PL.RESET_ON_MANUAL_ADJUST`

True resets loss/maxed-out history when a manual change lowers a latency that was at/above the configured maximum; False keeps history. Not every manual edit resets it.

**Default:** `true`

**Values / validation:** True / False.

- **Canonical name:** `AUDIO.PACKET_LOSS.RESET_ON_MANUAL_ADJUST` (CLI `--audio-packet-loss-reset-on-manual-adjust`, ENV `ASHA_AUDIO_PACKET_LOSS_RESET_ON_MANUAL_ADJUST`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `PacketLossSettings.reset_on_manual_adjust`
- **CLI:** `--pl-reset-on-manual-adjust`
- **Environment:** `ASHA_PL_RESET_ON_MANUAL_ADJUST` (default namespace)
- **Refresh:** session reconstruction, no live refresh


