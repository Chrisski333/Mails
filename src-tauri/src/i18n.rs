//! Translations for the texts the core shows itself (menus, tray, dialogs,
//! notifications).
//!
//! The texts come from the interface's translation file
//! (ui/shared/i18n.js); scripts/gen-i18n.js copies the keys the core uses
//! into `src-tauri/i18n.json`, embedded here. English is the fallback for a
//! key missing in another language - exactly as in the interface.

use serde_json::Value;
use std::sync::LazyLock;

static DATA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../i18n.json")).expect("i18n.json is valid JSON"));

/// Is `code` a language the program is translated into?
pub fn supported(code: &str) -> bool {
    DATA["strings"].get(code).is_some()
}

/// Resolve the language setting ('auto' or a code) to a supported code,
/// like I18N.resolveLanguage: 'auto' follows the system's locale.
pub fn resolve(setting: &str, system_locale: &str) -> String {
    if setting != "auto" && supported(setting) {
        return setting.to_string();
    }
    let lower = system_locale.to_lowercase();
    let mut code = lower.split(['-', '_']).next().unwrap_or("en").to_string();
    if code == "no" || code == "nn" {
        code = "nb".into(); // all Norwegian variants → Bokmål
    }
    if supported(&code) { code } else { "en".into() }
}

/// The locale of the operating system ("de-DE", "en-US" ...).
pub fn system_locale() -> String {
    sys_locale::get_locale().unwrap_or_else(|| "en-US".into())
}

/// Translate `key` into `lang`.
pub fn tr(lang: &str, key: &str) -> String {
    DATA["strings"][lang][key]
        .as_str()
        .or_else(|| DATA["strings"]["en"][key].as_str())
        .unwrap_or(key)
        .to_string()
}

/// Translate `key` and fill in placeholders ({name} → value).
pub fn tv(lang: &str, key: &str, vars: &[(&str, &str)]) -> String {
    let mut s = tr(lang, key);
    for (k, v) in vars {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert_eq!(resolve("auto", "de-AT"), "de");
        assert_eq!(resolve("auto", "nn_NO"), "nb");
        assert_eq!(resolve("auto", "ja-JP"), "en");
        assert_eq!(resolve("fr", "de-DE"), "fr");
        assert_eq!(tr("de", "menuEdit"), "Bearbeiten");
        assert_eq!(tr("xx", "menuEdit"), "Edit");
        let unknown = "noSuchKey";
        assert_eq!(tr("de", unknown), unknown);
    }
}
