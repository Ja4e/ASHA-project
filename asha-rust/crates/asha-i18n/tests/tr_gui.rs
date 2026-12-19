// GUI translation smoke: compile the real PO catalog to MO in a
// temporary directory, then apply it through the same tr! macro the
// widgets call. No compiled artifacts are stored in the repository.
#[test]
fn tr_resolves_the_packaged_catalog() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let po = std::fs::read_to_string(repo.join("po/de.po")).unwrap();
    let cat = asha_i18n::Catalog::from_po_text(&po);
    let locale_dir = std::env::temp_dir().join(format!("asha-tr-gui-{}", std::process::id()));
    let mo_dir = locale_dir.join("de/LC_MESSAGES");
    std::fs::create_dir_all(&mo_dir).unwrap();
    std::fs::write(mo_dir.join("asha-manager.mo"), cat.to_mo_bytes()).unwrap();
    // install() is process-global; point it at the generated locale tree.
    std::env::set_var("ASHA_LOCALE_DIR", &locale_dir);
    asha_i18n::install(Some("de"));
    let _ = std::fs::remove_dir_all(&locale_dir);
    assert_eq!(asha_i18n::tr!("Start Discovery"), "Suche starten");
    assert_eq!(asha_i18n::tr!("Quit ASHA Manager"), "ASHA Manager beenden");
    assert_eq!(asha_i18n::tr!("Battery:"), "Batterie:");
    // untranslated → English source:
    assert_eq!(
        asha_i18n::tr!("a string with no translation"),
        "a string with no translation"
    );
}
