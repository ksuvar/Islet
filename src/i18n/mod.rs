//! `t("key")` lookup. Strings live in per-feature files `i18n/<lang>/<feature>.json`, merged per language.
//! en + tr are complete; every other language falls back to en per key.
//! Add a feature's strings: `en/<feature>.json` + `tr/<feature>.json` and ONE line in `files!`.
//! Add a language: a `<code>/` folder with the same files and one line in `table()`.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// (code, native name) for the language picker; "auto" follows the Windows display language.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("auto", "Same as Windows"),
    ("en", "English"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("pt-BR", "Português (Brasil)"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("cs", "Čeština"),
    ("uk", "Українська"),
    ("ru", "Русский"),
    ("tr", "Türkçe"),
    ("id", "Bahasa Indonesia"),
    ("vi", "Tiếng Việt"),
    ("th", "ไทย"),
    ("hi", "हिन्दी"),
    ("ar", "العربية"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh-Hans", "简体中文"),
    ("zh-Hant", "繁體中文"),
];

type Table = HashMap<String, String>;

/// Every language folder has these files (one line per feature).
macro_rules! files {
    ($lang:literal) => {
        [
            include_str!(concat!($lang, "/core.json")),
            include_str!(concat!($lang, "/settings.json")),
            include_str!(concat!($lang, "/music.json")),
            include_str!(concat!($lang, "/gaming.json")),
            include_str!(concat!($lang, "/capture.json")),
        ]
    };
}

/// Merges one language's files; a file that does not parse is skipped (the test catches it).
fn merge(files: &[&str]) -> Table {
    files.iter().flat_map(|f| serde_json::from_str::<Table>(f).unwrap_or_default()).collect()
}
static EN: LazyLock<Table> = LazyLock::new(|| merge(&files!("en")));
static TR: LazyLock<Table> = LazyLock::new(|| merge(&files!("tr")));
/// Index into LANGUAGES of the active language.
static CUR: AtomicUsize = AtomicUsize::new(1);

fn table(code: &str) -> Option<&'static Table> {
    match code {
        "tr" => Some(&TR),
        _ => None,
    }
}

/// Windows display language as one of our codes ("tr", "en", "pt-BR", ...).
pub fn windows_language() -> String {
    use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
    let mut buf = [0u16; 85];
    let n = unsafe { LCIDToLocaleName(GetUserDefaultUILanguage() as u32, Some(&mut buf), 0) };
    let name = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
    let base = name.split('-').next().unwrap_or("en");
    match name.as_str() {
        "pt-BR" => "pt-BR".into(),
        n if n.starts_with("zh-TW") || n.starts_with("zh-HK") || n.starts_with("zh-Hant") => "zh-Hant".into(),
        n if n.starts_with("zh") => "zh-Hans".into(),
        _ if LANGUAGES.iter().any(|(c, _)| *c == base) => base.into(),
        _ => "en".into(),
    }
}

/// `code` is a settings value: "auto" or a code from LANGUAGES.
pub fn set_language(code: &str) {
    let code = if code == "auto" { windows_language() } else { code.to_string() };
    let i = LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(1);
    CUR.store(i, Ordering::Relaxed);
    crate::log_info!("language: {}", LANGUAGES[i].0);
}

pub fn current() -> &'static str {
    LANGUAGES[CUR.load(Ordering::Relaxed)].0
}

/// Translated string; falls back to English, then to the key itself.
pub fn t(key: &'static str) -> &'static str {
    table(current())
        .and_then(|t| t.get(key))
        .or_else(|| EN.get(key))
        .map(|s| s.as_str())
        .unwrap_or(key)
}

/// The active table merged over English, for the settings UI.
pub fn strings() -> serde_json::Value {
    let mut m: serde_json::Map<String, serde_json::Value> =
        EN.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect();
    if let Some(t) = table(current()) {
        m.extend(t.iter().map(|(k, v)| (k.clone(), v.clone().into())));
    }
    m.into()
}

#[cfg(test)]
mod tests {
    #[test]
    fn files_parse_without_duplicate_keys() {
        for (lang, files) in [("en", files!("en")), ("tr", files!("tr"))] {
            let mut seen = std::collections::HashSet::new();
            for (i, f) in files.iter().enumerate() {
                let t: super::Table = serde_json::from_str(f).unwrap_or_else(|e| panic!("{lang} file #{i}: {e}"));
                for k in t.keys() {
                    assert!(seen.insert(k.clone()), "{lang}: key {k} is in two files");
                }
            }
        }
    }

    #[test]
    fn tables_complete() {
        let (en, tr) = (&*super::EN, &*super::TR);
        assert!(!en.is_empty());
        let missing: Vec<_> = en.keys().filter(|k| !tr.contains_key(*k)).collect();
        assert!(missing.is_empty(), "tr missing {missing:?}");
        let extra: Vec<_> = tr.keys().filter(|k| !en.contains_key(*k)).collect();
        assert!(extra.is_empty(), "tr has keys en lacks {extra:?}");
        super::set_language("tr");
        assert_eq!(super::t("menu.quit"), "Islet'ten çık");
        assert_eq!(super::t("no.such.key"), "no.such.key");
        super::set_language("de");
        assert_eq!(super::t("menu.quit"), "Quit Islet");
    }
}
