//! The words of the tray and the notifications: the same files the page in the window uses.

use std::collections::HashMap;

use tauri::AppHandle;

type Words = HashMap<String, String>;

pub struct Texts {
    own: Words,
    english: Words,
}

impl Texts {
    /// In the language of the computer, or in English when the window does not have it either.
    pub fn load(app: &AppHandle) -> Self {
        let locale = sys_locale::get_locale().unwrap_or_default();
        Self { own: words(app, language(&locale)), english: words(app, "en") }
    }

    pub fn get<'a>(&'a self, key: &'a str) -> &'a str {
        self.own.get(key).or_else(|| self.english.get(key)).map_or(key, String::as_str)
    }
}

fn words(app: &AppHandle, language: &str) -> Words {
    let file = app.asset_resolver().get(format!("i18n/{language}.json"));
    file.and_then(|file| serde_json::from_slice(file.bytes()).ok()).unwrap_or_default()
}

/// `pt-BR`, `de_DE.UTF-8` and `C` to the names of the files.
fn language(locale: &str) -> &str {
    locale.split(['-', '_', '.']).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locale_is_cut_to_its_language() {
        for (locale, expected) in [("pt-BR", "pt"), ("de_DE.UTF-8", "de"), ("ru", "ru"), ("C", "C"), ("", "")]
        {
            assert_eq!(language(locale), expected);
        }
    }
}
