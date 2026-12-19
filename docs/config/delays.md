# DELAYS Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**1 registered setting.** Master no-delays switch for retry and connection pacing.

### `DELAYS.OFF`

Master no-delays switch: forces configured retry/connection pacing waits to zero.

**Default:**

```json
true
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `RUNTIME.DELAYS.OFF` (CLI `--runtime-delays-off`, ENV `ASHA_RUNTIME_DELAYS_OFF`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--delays-off`
- **Environment:** `ASHA_DELAYS_OFF`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)
