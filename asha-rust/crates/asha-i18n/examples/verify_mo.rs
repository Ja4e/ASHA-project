fn main() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../dist/locale/de/LC_MESSAGES/asha-manager.mo");
    let cat = asha_i18n::Catalog::from_mo_file(&path).unwrap();
    println!("compiled MO entries: {}", cat.len());
    assert!(cat.lookup("Start Discovery") == Some("Suche starten"));
    assert!(
        cat.lookup("Application shutdown complete")
            == Some("Herunterfahren der Anwendung abgeschlossen")
    );
    println!("packaging MO verified: OK");
}
