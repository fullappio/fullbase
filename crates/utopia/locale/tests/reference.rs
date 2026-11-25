//! Reference and equivalence tests for `utopia-locale`.
//!
//! The PHP reference registers every published code from its exact translation
//! file, else its two-letter file, else English, and always falls back to
//! English (`app/init/locales.php`, `app/init/resources/request.php`). The
//! Worker reads the same files and looks a text up in the requested language,
//! then its two-letter language, then English, treating an empty text as
//! missing (`crates/fullboard/worker/src/locale.rs`).
//!
//! These tests prove that a [`Languages`] value registered the PHP way answers
//! every code exactly like the Worker's lookup, and pin the representative
//! locales (en, fr, ar, he, ja, ru, pl), the right-to-left flags and the
//! missing/empty/placeholder edge cases. The checkout's catalogs are read
//! directly; the tests are skipped when the crate is built outside it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use utopia_locale::{Error, Languages, Locale, Missing, Translations};

/// `app/config/locale` in the checkout, when it is there.
fn locale_directory() -> Option<PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../app/config/locale");
    directory.is_dir().then_some(directory)
}

/// `app/config/locale/translations`.
fn translations(directory: &Path) -> PathBuf {
    directory.join("translations")
}

/// The codes `codes.php` publishes, in order.
fn codes(directory: &Path) -> Vec<String> {
    let source = std::fs::read_to_string(directory.join("codes.php")).unwrap();
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("\"code\" => \"")?;
            Some(rest.split('"').next()?.to_owned())
        })
        .collect()
}

fn map(path: &Path) -> BTreeMap<String, String> {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn dictionaries(directory: &Path) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(translations(directory))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let code = path.file_stem().unwrap().to_str().unwrap().to_owned();
            (code, map(&path))
        })
        .collect()
}

/// The file `app/init/locales.php` registers a code from: its own, else its
/// two-letter language's, else English.
fn registered_file(directory: &Path, code: &str) -> PathBuf {
    let directory = translations(directory);
    let exact = directory.join(format!("{code}.json"));
    if exact.is_file() {
        return exact;
    }
    if let Some(language) = code.get(..2)
        && directory.join(format!("{language}.json")).is_file()
    {
        return directory.join(format!("{language}.json"));
    }
    directory.join("en.json")
}

/// Every published code registered the way `app/init/locales.php` does it,
/// with exceptions off as that file sets them.
fn php_languages(directory: &Path, codes: &[String]) -> Languages {
    let mut languages = Languages::new();
    languages.set_exceptions(false);
    for code in codes {
        languages.load(code, &registered_file(directory, code)).unwrap();
    }
    languages
}

/// The Worker's `translate()`: the requested language, its two-letter
/// language, then English; an empty text is missing at every step.
fn worker_text<'a>(
    dictionaries: &'a BTreeMap<String, BTreeMap<String, String>>,
    locale: &str,
    key: &str,
) -> Option<&'a str> {
    dictionaries
        .get(locale)
        .or_else(|| locale.get(..2).and_then(|language| dictionaries.get(language)))
        .and_then(|texts| texts.get(key))
        .filter(|text| !text.is_empty())
        .or_else(|| dictionaries.get("en").and_then(|texts| texts.get(key)).filter(|text| !text.is_empty()))
        .map(String::as_str)
}

/// Every published code, every key of every catalog: the PHP registration read
/// through [`Locale`] answers exactly like the Worker's lookup.
#[test]
fn every_code_agrees_with_the_workers_lookup() {
    let Some(directory) = locale_directory() else { return };
    let codes = codes(&directory);
    assert!(codes.len() > 70, "the catalog publishes {} codes", codes.len());
    assert!(codes.contains(&"ar-ae".to_owned()) && codes.contains(&"fr".to_owned()));

    let dictionaries = dictionaries(&directory);
    let keys: BTreeSet<&str> = dictionaries.values().flat_map(|texts| texts.keys().map(String::as_str)).collect();
    assert!(keys.contains("settings.direction") && keys.contains("countries.us"));

    let languages = php_languages(&directory, &codes);
    // `Locale::getLanguages()`: every code, in publication order.
    assert_eq!(languages.names().collect::<Vec<_>>(), codes.iter().map(String::as_str).collect::<Vec<_>>());

    for code in &codes {
        let mut locale = Locale::new(&languages, code).unwrap();
        locale.set_fallback("en").unwrap();
        for &key in &keys {
            let php = locale.text(key, Missing::Null, &[]).unwrap();
            assert_eq!(php.as_deref(), worker_text(&dictionaries, code, key), "{code} {key}");
        }
    }
}

/// The reference texts and direction flags of the representative locales.
#[test]
fn representative_locales_keep_their_reference_texts() {
    let Some(directory) = locale_directory() else { return };
    let mut languages = Languages::new();
    for code in ["en", "fr", "ar", "he", "ja", "ru", "pl"] {
        languages.load(code, &translations(&directory).join(format!("{code}.json"))).unwrap();
    }

    let reference = [
        ("en", "ltr", "Unknown", "United States", "Europe"),
        ("fr", "ltr", "Inconnu", "États-Unis", "Europe"),
        ("ar", "rtl", "مجهول", "الولايات المتحدة", "أوروبا"),
        ("he", "rtl", "לא ידוע", "ארצות הברית", "אירופה"),
        ("ja", "ltr", "不明", "アメリカ", "ヨーロッパ"),
        ("ru", "ltr", "Неизвестно", "Соединенные Штаты", "Европа"),
        ("pl", "ltr", "Nieznany", "Stany Zjednoczone", "Europa"),
    ];
    for (code, direction, unknown, united_states, europe) in reference {
        let mut locale = Locale::new(&languages, code).unwrap();
        locale.set_fallback("en").unwrap();
        for (key, expected) in [
            ("settings.direction", direction),
            ("locale.country.unknown", unknown),
            ("countries.us", united_states),
            ("continents.eu", europe),
        ] {
            assert_eq!(locale.text(key, Missing::Key, &[]).unwrap().as_deref(), Some(expected), "{code} {key}");
        }
    }
}

/// Right-to-left is a translation (`settings.direction`): exactly Arabic,
/// Moroccan Arabic, Persian, Hebrew and Urdu are `rtl`. (`la.json` carries
/// `ltr*`, a catalog typo outside this crate, so the test does not demand
/// that every value be one of the two.)
#[test]
fn right_to_left_is_an_explicit_catalog_key() {
    let Some(directory) = locale_directory() else { return };
    let dictionaries = dictionaries(&directory);
    let mut rtl = Vec::new();
    for (code, texts) in &dictionaries {
        if texts.get("settings.direction").map(String::as_str) == Some("rtl") {
            rtl.push(code.as_str());
        }
    }
    assert_eq!(rtl, ["ar", "ar-ma", "fa", "he", "ur"]);
}

/// A requested code is accepted only when it is published, exactly: case and
/// region matter. A code without its own file (`ar-ae`, `en-gb`) reads its
/// two-letter language, as `app/init/locales.php` registers it.
#[test]
fn requested_codes_are_exact_and_case_sensitive() {
    let Some(directory) = locale_directory() else { return };
    let codes = codes(&directory);
    let languages = php_languages(&directory, &codes);

    for code in ["ar-ae", "en-gb", "fr", "pl"] {
        assert!(languages.contains(code), "{code} is published");
    }
    for code in ["xx", "EN", "fr-FR", ""] {
        assert!(!languages.contains(code), "{code} is not published");
    }

    let mut emirati = Locale::new(&languages, "ar-ae").unwrap();
    emirati.set_fallback("en").unwrap();
    assert_eq!(emirati.text("countries.us", Missing::Key, &[]).unwrap().as_deref(), Some("الولايات المتحدة"));
    assert_eq!(emirati.text("settings.direction", Missing::Key, &[]).unwrap().as_deref(), Some("rtl"));

    let mut british = Locale::new(&languages, "en-gb").unwrap();
    british.set_fallback("en").unwrap();
    assert_eq!(british.text("countries.us", Missing::Key, &[]).unwrap().as_deref(), Some("United States"));
}

/// Callers lower-case the ISO country code before the lookup
/// (`GeoRecord::getCountryName()`, `locale.rs::country_name()`); the catalogs
/// key countries that way and keep the uppercase form missing.
#[test]
fn country_codes_are_looked_up_lowercase() {
    let Some(directory) = locale_directory() else { return };
    let codes = codes(&directory);
    let languages = php_languages(&directory, &codes);
    let locale = Locale::new(&languages, "en").unwrap();

    for country in ["US", "IL", "JP", "RU", "PL", "GB"] {
        let key = format!("countries.{}", country.to_ascii_lowercase());
        assert!(locale.text(&key, Missing::Null, &[]).unwrap().is_some(), "{country}");
    }
    assert_eq!(
        locale.text("countries.US", Missing::Key, &[]).unwrap().as_deref(),
        Some("{{countries.US}}"),
        "the catalog keys countries lower-case"
    );
}

/// An unknown locale is rejected while exceptions are on. With them off it can
/// be constructed and named as a fallback, but its own lookup raises PHP's
/// `TypeError`: an unknown default never falls back.
#[test]
fn unknown_locales_are_rejected_or_read_nothing() {
    let Some(directory) = locale_directory() else { return };
    let english = std::fs::read(translations(&directory).join("en.json")).unwrap();

    let mut strict = Languages::new();
    strict.insert_json("en", &english).unwrap();
    assert_eq!(Locale::new(&strict, "xx").unwrap_err(), Error::Exception("Locale not found".into()));

    let mut lax = Languages::new();
    lax.set_exceptions(false);
    lax.insert_json("en", &english).unwrap();
    let unknown = Locale::new(&lax, "xx").unwrap();
    assert_eq!(unknown.text("countries.us", Missing::Key, &[]).unwrap_err().php_class(), "TypeError");
    let with_fallback = Locale::with(&lax, "xx", Some("en"));
    assert_eq!(with_fallback.text("countries.us", Missing::Key, &[]).unwrap_err().php_class(), "TypeError");

    // An unknown *fallback* is ignored, as PHP's `self::$language[$name] ?? []`.
    let locale = Locale::with(&lax, "en", Some("xx"));
    assert_eq!(locale.text("countries.us", Missing::Key, &[]).unwrap().as_deref(), Some("United States"));
}

/// An empty translation is missing: the fallback supplies it, and without a
/// fallback the key is still registered, so it is `{{key}}` (or the caller's
/// default), never the empty text. `ur.json` has an empty `countries.rw`.
#[test]
fn empty_translations_fall_back_and_never_reach_the_caller() {
    let Some(directory) = locale_directory() else { return };
    let urdu = std::fs::read(translations(&directory).join("ur.json")).unwrap();
    let english = std::fs::read(translations(&directory).join("en.json")).unwrap();

    let mut languages = Languages::new();
    languages.insert_json("ur", &urdu).unwrap();
    languages.insert_json("en", &english).unwrap();
    let mut locale = Locale::new(&languages, "ur").unwrap();
    locale.set_fallback("en").unwrap();
    assert_eq!(locale.text("countries.rw", Missing::Key, &[]).unwrap().as_deref(), Some("Rwanda"));

    // No fallback: the key exists, so no error, but the text is the missing key.
    let alone = Locale::new(&languages, "ur").unwrap();
    assert_eq!(alone.text("countries.rw", Missing::Key, &[]).unwrap().as_deref(), Some("{{countries.rw}}"));
    assert_eq!(alone.text("countries.rw", Missing::Text(""), &[]).unwrap().as_deref(), Some(""));
    assert_eq!(alone.text("countries.rw", Missing::Null, &[]).unwrap(), None);
}

/// A placeholder that is not passed stays in the text, and a passed one is
/// replaced everywhere. The catalog's session alert has several.
#[test]
fn missing_placeholders_stay_literal() {
    let Some(directory) = locale_directory() else { return };
    let codes = codes(&directory);
    let languages = php_languages(&directory, &codes);
    let locale = Locale::new(&languages, "en").unwrap();

    let text = locale.text("emails.sessionAlert.body", Missing::Key, &[("project", "Demo")]).unwrap().unwrap();
    assert!(text.contains("{{project}}") == false, "{text}");
    assert!(text.contains("Demo"), "{text}");
    for placeholder in ["{{date}}", "{{year}}", "{{time}}", "{{b}}", "{{/b}}"] {
        assert!(text.contains(placeholder), "{placeholder} stays in {text}");
    }
    assert_eq!(
        locale.text("emails.sessionAlert.subject", Missing::Key, &[]).unwrap().as_deref(),
        Some("Security alert: new session on your {{project}} account")
    );
}

/// Only `{{name}}` is a placeholder: the reference has no ICU plural,
/// number, date or currency formatting, so a plural pattern is plain text and
/// its `#`/`{count, ...}` syntax is untouched.
#[test]
fn only_double_braced_placeholders_are_interpolated() {
    let mut languages = Languages::new();
    languages.insert(
        "en",
        Translations::from_iter([
            ("minutes".to_owned(), "{count, plural, one {# minute} other {# minutes}}".to_owned()),
            ("braced".to_owned(), "{{count}} minutes".to_owned()),
        ]),
    );
    let locale = Locale::new(&languages, "en").unwrap();

    assert_eq!(
        locale.text("minutes", Missing::Key, &[("count", "1")]).unwrap().as_deref(),
        Some("{count, plural, one {# minute} other {# minutes}}")
    );
    assert_eq!(locale.text("braced", Missing::Key, &[("count", "1")]).unwrap().as_deref(), Some("1 minutes"));
}
