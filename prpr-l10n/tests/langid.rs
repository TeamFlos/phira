use prpr_l10n::{fallback_langid, LanguageIdentifier, Lazy, FALLBACK_LANG, LANGS, LANG_IDENTS, LANG_NAMES};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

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

fn sort_key<'a>(tag: &'a str, name: &'a str) -> (String, &'a str, &'a str) {
    let letters = name
        .nfkd()
        .filter(|c| c.is_alphabetic() && !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase();
    (letters, name, tag)
}

#[test]
fn check_lang_order() {
    let mut indices: Vec<usize> = (0..LANGS.len()).collect();
    indices.sort_by_key(|&i| sort_key(LANGS[i], LANG_NAMES[i]));
    let expected: Vec<&str> = indices.iter().map(|&i| LANGS[i]).collect();
    assert_eq!(LANGS, expected.as_slice(), "LANGS must be sorted by display name (NFKD base letters, then name, then tag)");
}
