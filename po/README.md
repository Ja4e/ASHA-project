# The translation catalogs, in gettext style.

## The two catalogs

| File | Contents | Looked up by |
| --- | --- | --- |
| `asha-manager-gui.pot` | Every GTK label/button/title string (36 in 0.0.1) | `tr!()` at widget build |
| `asha-manager-logs.pot` | Every STATIC log line (134 in 0.0.1) | the single log funnel (`log_with`) |

GUI strings translate what the window shows; log strings translate
what the terminal/log file shows. They are separate catalogs because
translators opt into them separately — a desktop user wants the GUI
in their language, a log reader may want the original English line to
paste into a bug report.

## How to translate (the normal gettext flow)

```sh
cp po/asha-manager-gui.pot po/de.po        # one file per language,
cp po/asha-manager-logs.pot po/de-logs.po  # or keep both domains in
                                          # one de.po — the loader
                                          # reads either
# edit po/de.po: fill the msgstr "" lines
```

Add the language code to `po/LINGUAS` (one per line) so packaging
finds it. Then either:

* let the release process compile: `tools/compile_po.py` turns
  `po/de.po` into the `.mo` files the packaging installs, or
* run the app straight from a checkout — the loader falls back to
  reading `po/<lang>.po` directly when no installed `.mo` exists.

## What NOT to translate (the policy)

* **Dynamic log lines** — anything the code builds with `format!` at
  runtime (`ASHA device ready: {mac}`, `Error handling event …`) is
  deliberately NOT in the catalog: the line embeds device names, MAC
  addresses, counts and paths that must stay verbatim for support
  and for log comparison. The funnel looks static lines up by their
  exact literal; formatted lines pass through untouched, in English,
  by design.
* **Identifiers inside lines** — `APP.DISCONNECT_ON_EXIT`,
  `/org/bluez/hci0`, config keys, MAC-shaped placeholders: keep
  them exactly as they are inside an otherwise translated line.
* **The GUI's device/status values** — names, statuses and
  measurement values the backend feeds the window are data, not UI
  strings; only labels/buttons/headings are translatable.

## Regenerating the templates after code changes

```sh
python3 tools/gen_pot.py --all
```

The extractor is dependency-free (it scans the `tr!` call sites and
the static logger/tracing literals). Source references
(`#: file:line`) are preserved, so translators' comments and
fuzzy-state survive a regen when using standard tools (`msgmerge`)
or this repo's `tools/merge_pot.py`.

## Testing a translation

```sh
ASHA_LANGUAGE=de ./asha-manager        # config APP.LANGUAGE=de also works
```

Missing entries fall back to English automatically — a catalog can
ship half-translated without breaking anything.
