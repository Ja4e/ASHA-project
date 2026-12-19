// GUI translation smoke: the catalog the evidence run used, applied
// through the same tr! macro the widgets call.
#[test]
fn tr_resolves_the_packaged_catalog() {
    // install() is process-global; point it at this checkout's dist/locale.
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dist/locale");
    std::env::set_var("ASHA_LOCALE_DIR", locale_dir);
    asha_i18n::install(Some("de"));
    assert_eq!(asha_i18n::tr!("Start Discovery"), "Suche starten");
    assert_eq!(asha_i18n::tr!("Quit ASHA Manager"), "ASHA Manager beenden");
    assert_eq!(asha_i18n::tr!("Battery:"), "Batterie:");
    // untranslated → English source:
    assert_eq!(
        asha_i18n::tr!("a string with no translation"),
        "a string with no translation"
    );
}
