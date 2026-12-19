// GUI translation smoke: the catalog the evidence run used, applied
// through the same tr! macro the widgets call.
#[test]
fn tr_resolves_the_packaged_catalog() {
    // install() is process-global; point it at the evidence layout.
    std::env::set_var(
        "ASHA_LOCALE_DIR",
        "/home/z/my-project/work/r8/ASHA-manager-0.0.1/dist/locale",
    );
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
