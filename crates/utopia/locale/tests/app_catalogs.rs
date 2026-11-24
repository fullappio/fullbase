//! The translations the Worker embeds, read the way `app/init/locales.php`
//! registers them: a locale code takes its own translation file, and English is
//! the fallback for keys that file lacks or leaves empty.
//!
//! The test reads the checkout's `app/config/locale/translations`; it is skipped
//! when the crate is built on its own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use utopia_locale::{Languages, Locale, Missing};

fn directory() -> Option<PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../app/config/locale/translations");
    directory.is_dir().then_some(directory)
}

fn translations(path: &Path) -> BTreeMap<String, String> {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Every entry of every file is kept, and every key English has resolves to the
/// file's non-empty text, else to English: an empty text is missing, as in
/// `Utopia\Locale\Locale` since the fix for `CLOUD-3QX0`.
#[test]
fn catalog_locales_fall_back_to_english() {
    let Some(directory) = directory() else { return };
    let english_path = directory.join("en.json");
    let english = translations(&english_path);
    let english_bytes = std::fs::read(&english_path).unwrap();
    assert!(!english.is_empty());

    let mut files: Vec<PathBuf> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    files.sort();
    assert!(!files.is_empty());

    for path in files {
        let code = path.file_stem().unwrap().to_str().unwrap();
        let own = translations(&path);
        let mut languages = Languages::new();
        languages.insert_json(code, &std::fs::read(&path).unwrap()).unwrap();
        languages.insert_json("en", &english_bytes).unwrap();
        let mut locale = Locale::new(&languages, code).unwrap();
        locale.set_fallback("en").unwrap();

        // `insert_json` keeps every entry of the file; nothing is dropped.
        assert_eq!(locale.translations().unwrap().len(), own.len(), "{code}");

        for (key, own_text) in &own {
            let text = locale.text(key, Missing::Key, &[]).unwrap().expect("a registered key resolves");
            if own_text.is_empty() {
                match english.get(key) {
                    Some(english_text) => assert_eq!(text, *english_text, "{code} {key} must fall back to English"),
                    None => assert_eq!(text, format!("{{{{{key}}}}}"), "{code} {key} has no text anywhere"),
                }
            } else {
                assert_eq!(text, *own_text, "{code} {key} keeps its translation");
            }
            assert!(!text.is_empty(), "{code} {key} is never empty");
        }

        for (key, english_text) in &english {
            let text = locale.text(key, Missing::Key, &[]).unwrap().expect("English has every key");
            let expected = own.get(key).filter(|text| !text.is_empty()).unwrap_or(english_text);
            assert_eq!(text, *expected, "{code} {key} must fall back to English");
        }
    }
}
