# GTK_APP Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**1 registered setting.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Desktop application identity.

### `GTK_APP.APPLICATION_ID`

GTK application identifier, normally a stable reverse-DNS name. Changing it affects desktop/application identity, not BlueZ service identity.

**Default:**

```json
"com.asha.manager"
```

**Values / validation:** GLib application ID: at least two dot-separated elements of A-Z a-z 0-9 _ -, no element starting with a digit, at most 255 characters; session restart required.

- **Canonical name:** `UI.APPLICATION.APPLICATION_ID` (CLI `--ui-application-application-id`, ENV `ASHA_UI_APPLICATION_APPLICATION_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--gtk-app-application-id`
- **Environment:** `ASHA_GTK_APP_APPLICATION_ID`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

