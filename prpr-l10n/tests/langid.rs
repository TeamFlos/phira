use prpr_l10n::{fallback_langid, LanguageIdentifier, Lazy, FALLBACK_LANG, LANGS, LANG_IDENTS};

#[test]
fn check_langid() {
    // Lang ID is illegal if panicked
    Lazy::force(&LANG_IDENTS);
}

#[test]
fn check_fallback_lang() {
    let fallback: LanguageIdentifier = FALLBACK_LANG.parse().expect("FALLBACK_LANG must be a valid language identifier");
    assert_eq!(fallback, fallback_langid!(), "FALLBACK_LANG and fallback_langid!() must agree");
    assert!(LANGS.contains(&FALLBACK_LANG), "FALLBACK_LANG must be registered in LANGS");
    assert!(LANG_IDENTS.contains(&fallback_langid!()), "fallback language must be registered in LANG_IDENTS");
}
