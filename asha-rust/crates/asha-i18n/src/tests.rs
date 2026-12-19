// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The i18n tooling's own tests: the PO subset, the MO round-trip,
//! the locale resolution, and — the behavior that matters most —
//! the exact fallback (a missing translation returns the source).

use super::*;

#[test]
fn po_basics_msgid_msgstr_and_comments() {
    let po = r#"
# German translations for ASHA Manager.
#: widgets.rs:678
#. The discovery button
msgid "Start Discovery"
msgstr "Gerätesuche starten"

msgid "Stop Discovery"
msgstr "Gerätesuche beenden"
"#;
    let es = parse_po(po);
    assert_eq!(es.len(), 2);
    assert_eq!(es[0].msgid, "Start Discovery");
    assert_eq!(es[0].msgstr, ["Gerätesuche starten"]);
    assert_eq!(es[0].comments.len(), 2, "ref + comment preserved");
    assert_eq!(es[1].msgstr, ["Gerätesuche beenden"]);
}

#[test]
fn po_continuations_and_escapes() {
    let po = r#"
msgid ""
"Channel selections are pending a device: the labels are placeholders "
"until the first save."
msgstr ""
"Kanalauswahl wartet auf ein Gerät: die Beschriftungen sind "
"Platzhalter bis zur ersten Speicherung."
"#;
    let es = parse_po(po);
    assert_eq!(es.len(), 1);
    assert!(es[0].msgid.starts_with("Channel selections"));
    assert!(es[0].msgstr[0].starts_with("Kanalauswahl"));
}

#[test]
fn po_plural_entries_parse() {
    let po = r#"
msgid "One device connected"
msgid_plural "%d devices connected"
msgstr[0] "Ein Gerät verbunden"
msgstr[1] "%d Geräte verbunden"
"#;
    let es = parse_po(po);
    assert_eq!(es.len(), 1);
    assert_eq!(es[0].msgid_plural.as_deref(), Some("%d devices connected"));
    assert_eq!(es[0].msgstr.len(), 2);
}

#[test]
fn po_newline_escape_round_trips_through_quote() {
    let s = "line one\nline two \"quoted\"\ttab \\ back";
    let quoted = quote(s);
    assert_eq!(unquote(&quoted), s);
}

#[test]
fn po_lenient_recovery_from_a_broken_line() {
    // A half-saved file: garbage mid-catalog must not hide later
    // entries.
    let po = "msgid \"Good one\"\nmsgstr \"Gut\"\ngarbage without quotes\nmsgid \"Good two\"\nmsgstr \"Auch gut\"\n";
    let es = parse_po(po);
    assert_eq!(es.len(), 2);
    assert_eq!(es[1].msgid, "Good two");
}

#[test]
fn catalog_skips_empty_and_untranslated() {
    let es = parse_po("msgid \"Kept\"\nmsgstr \"Behalten\"\nmsgid \"Dropped\"\nmsgstr \"\"\n");
    let cat = Catalog::from_entries(&es);
    assert_eq!(cat.lookup("Kept"), Some("Behalten"));
    assert_eq!(cat.lookup("Dropped"), None, "empty msgstr = untranslated");
}

#[test]
fn catalog_plural_entry_uses_first_form() {
    let es = parse_po(
        "msgid \"One device connected\"\nmsgid_plural \"%d devices connected\"\nmsgstr[0] \"Ein Gerät verbunden\"\nmsgstr[1] \"%d Geräte verbunden\"\n",
    );
    let cat = Catalog::from_entries(&es);
    assert_eq!(
        cat.lookup("One device connected"),
        Some("Ein Gerät verbunden")
    );
}

#[test]
fn mo_round_trip() {
    let mut cat = Catalog::from_po_text(
        "msgid \"Start Discovery\"\nmsgstr \"Gerätesuche starten\"\nmsgid \"Quit ASHA Manager\"\nmsgstr \"ASHA Manager beenden\"\n",
    );
    assert_eq!(cat.len(), 2);
    let bytes = cat.to_mo_bytes();
    let back = Catalog::from_mo_bytes(&bytes).expect("valid MO");
    assert_eq!(back.lookup("Start Discovery"), Some("Gerätesuche starten"));
    assert_eq!(
        back.lookup("Quit ASHA Manager"),
        Some("ASHA Manager beenden")
    );
    // UTF-8 survives the fixed-offset reading.
    cat = Catalog::from_po_text("msgid \"Open setup\"\nmsgstr \"Einrichtung öffnen\"\n");
    let back = Catalog::from_mo_bytes(&cat.to_mo_bytes()).unwrap();
    assert_eq!(back.lookup("Open setup"), Some("Einrichtung öffnen"));
}

#[test]
fn mo_rejects_non_mo_bytes() {
    assert!(Catalog::from_mo_bytes(b"not an mo file at all").is_none());
    assert!(Catalog::from_mo_bytes(&[]).is_none());
}

#[test]
fn language_subtag_shapes() {
    assert_eq!(language_subtag("de_DE.UTF-8"), Some("de".to_string()));
    assert_eq!(language_subtag("pt-BR"), Some("pt".to_string()));
    assert_eq!(language_subtag("en"), Some("en".to_string()));
    assert_eq!(language_subtag("C"), None);
    assert_eq!(language_subtag("POSIX"), None);
    assert_eq!(language_subtag(""), None);
    assert_eq!(language_subtag("  "), None);
}

#[test]
fn tr_macro_falls_back_to_the_source_when_untranslated() {
    // No catalog installed in the test environment: the macro MUST
    // return the source string itself.
    assert_eq!(tr!("Start Discovery"), "Start Discovery");
    // And with a catalog: through the pure path (t reads the global;
    // here Catalog::lookup directly).
    let cat = Catalog::from_po_text("msgid \"Stop Discovery\"\nmsgstr \"Gerätesuche beenden\"\n");
    assert_eq!(cat.lookup("Stop Discovery"), Some("Gerätesuche beenden"));
    assert_eq!(cat.lookup("absent"), None);
}
