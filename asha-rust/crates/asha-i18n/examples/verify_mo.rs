fn main() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let po = std::fs::read_to_string(repo.join("po/de.po")).unwrap();
    let cat = asha_i18n::Catalog::from_po_text(&po);
    let mo_path = std::env::temp_dir().join(format!("asha-verify-{}.mo", std::process::id()));
    std::fs::write(&mo_path, cat.to_mo_bytes()).unwrap();
    let back = asha_i18n::Catalog::from_mo_file(&mo_path).unwrap();
    let _ = std::fs::remove_file(&mo_path);
    println!("compiled MO entries: {}", back.len());
    assert!(back.lookup("Start Discovery") == Some("Suche starten"));
    assert!(
        back.lookup("Application shutdown complete")
            == Some("Herunterfahren der Anwendung abgeschlossen")
    );
    println!("packaging MO verified: OK");
}
