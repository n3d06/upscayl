//! Reuses the Electron app's translations (renderer/locales/*.json), embedded at compile time.
use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::Value;

macro_rules! locales {
    ($($code:literal, $name:literal, $file:literal;)*) => {
        /// (code, display name, json)
        pub const LOCALES: &[(&str, &str, &str)] = &[
            $(($code, $name, include_str!(concat!("../../renderer/locales/", $file)))),*
        ];
    };
}

// Codes match localeAtom in renderer/atoms/translations-atom.ts.
locales! {
    "ar", "العربية", "ar.json";
    "caVAL", "Català (Valencià)", "ca-val.json";
    "de", "Deutsch", "de.json";
    "en", "English", "en.json";
    "es", "Español", "es.json";
    "fr", "Français", "fr.json";
    "hu", "Magyar", "hu.json";
    "id", "Bahasa Indonesia", "id.json";
    "it", "Italiano", "it.json";
    "ja", "日本語", "ja.json";
    "ms", "Bahasa Melayu", "ms.json";
    "pl", "Polski", "pl.json";
    "pt", "Português (Portugal)", "pt.json";
    "ptBR", "Português (Brasil)", "pt-br.json";
    "ru", "Русский", "ru.json";
    "th", "ไทย", "th.json";
    "tr", "Türkçe", "tr.json";
    "uk", "Українська", "uk.json";
    "vi", "Tiếng Việt", "vi.json";
    "zh", "简体中文", "zh.json";
}

/// Strings this port needs that the Electron locales don't have. English fallback for other languages.
const EXTRA: &[(&str, &str, &str)] = &[
    // (key, en, vi)
    ("GPUI.CLEAR", "Clear", "Bỏ chọn"),
    ("GPUI.CANCEL", "Cancel", "Hủy"),
    ("GPUI.STOPPED", "Stopped", "Đã dừng"),
    (
        "GPUI.ALREADY_DONE",
        "Already upscaled. Turn on \"Overwrite\" to run again.",
        "Ảnh này đã được upscale. Bật \"Ghi đè\" để chạy lại.",
    ),
    (
        "GPUI.RESET_CONFIRM",
        "All settings go back to defaults. This cannot be undone.",
        "Mọi cài đặt sẽ về mặc định. Không thể hoàn tác.",
    ),
    ("GPUI.SAVED", "Saved {data}", "Đã lưu {data}"),
    ("GPUI.PASS", "pass {data}", "lần {data}"),
    (
        "GPUI.CUSTOM_MODELS_PATH",
        "Custom models folder",
        "Thư mục model tùy chỉnh",
    ),
    ("GPUI.AUTO", "Auto", "Tự động"),
    ("GPUI.SHOW_LOGS", "Show logs", "Xem log"),
];

fn tables() -> &'static HashMap<&'static str, Value> {
    static T: OnceLock<HashMap<&'static str, Value>> = OnceLock::new();
    T.get_or_init(|| {
        LOCALES
            .iter()
            .filter_map(|(code, _, json)| Some((*code, serde_json::from_str(json).ok()?)))
            .collect()
    })
}

fn lookup(lang: &str, key: &str) -> Option<String> {
    let mut v = tables().get(lang)?;
    for part in key.split('.') {
        v = v.get(part)?;
    }
    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Translate a dotted key ("APP.FILE_SELECTION.TITLE"); falls back to English, then the key.
pub fn t(lang: &str, key: &str) -> String {
    if let Some((_, en, vi)) = EXTRA.iter().find(|(k, ..)| *k == key) {
        return if lang == "vi" { vi } else { en }.to_string();
    }
    lookup(lang, key)
        .or_else(|| lookup("en", key))
        .unwrap_or_else(|| key.to_string())
}

/// `t` plus "{data}" substitution, as used by the Electron locale strings.
pub fn td(lang: &str, key: &str, data: &str) -> String {
    t(lang, key).replace("{data}", data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_locale_parses() {
        assert_eq!(tables().len(), LOCALES.len());
    }

    #[test]
    fn lookups_and_fallbacks() {
        assert_eq!(t("en", "APP.FILE_SELECTION.TITLE"), "Step 1");
        assert_ne!(
            t("vi", "APP.FILE_SELECTION.SINGLE_MODE_TYPE"),
            "Select Image"
        );
        assert_eq!(t("xx", "APP.FILE_SELECTION.TITLE"), "Step 1");
        assert_eq!(t("en", "NOPE.KEY"), "NOPE.KEY");
        assert_eq!(t("de", "GPUI.CANCEL"), "Cancel");
        assert!(td("en", "ERRORS.GPU_ERROR.DESCRIPTION", "boom").contains("(boom)"));
    }
}
