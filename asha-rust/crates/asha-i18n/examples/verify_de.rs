fn main() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../po/de.po");
    let text = std::fs::read_to_string(path).unwrap();
    let cat = asha_i18n::Catalog::from_po_text(&text);
    println!("entries: {}", cat.len());
    assert_eq!(cat.lookup("Start Discovery"), Some("Suche starten"));
    assert_eq!(
        cat.lookup("Quit ASHA Manager"),
        Some("ASHA Manager beenden")
    );
    assert_eq!(cat.lookup("Battery:"), Some("Batterie:"));
    // MO round-trip of the real catalog:
    let mo = cat.to_mo_bytes();
    std::fs::write("/tmp/de_test.mo", &mo).unwrap();
    let back = asha_i18n::Catalog::from_mo_file(std::path::Path::new("/tmp/de_test.mo")).unwrap();
    assert_eq!(back.lookup("Cancel"), Some("Abbrechen"));
    println!("de.po parses, compiles to MO, and round-trips: OK");
}
