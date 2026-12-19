fn main() {
    let p =
        "/home/z/my-project/work/r8/ASHA-manager-0.0.1/dist/locale/de/LC_MESSAGES/asha-manager.mo";
    let cat = asha_i18n::Catalog::from_mo_file(std::path::Path::new(p)).unwrap();
    println!("compiled MO entries: {}", cat.len());
    assert!(cat.lookup("Start Discovery") == Some("Suche starten"));
    assert!(
        cat.lookup("Application shutdown complete")
            == Some("Herunterfahren der Anwendung abgeschlossen")
    );
    println!("packaging MO verified: OK");
}
