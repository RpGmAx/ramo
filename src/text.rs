//! The language of the window. Each sentence is written in both, where it is used.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Language {
    #[serde(rename = "en")]
    English,
    #[serde(rename = "fr")]
    French,
}

static FRENCH: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    static ONLY_HERE: std::cell::Cell<Option<Language>> = const { std::cell::Cell::new(None) };
}

impl Language {
    /// `locale` as systems write it: `fr-FR`, `fr_CA.UTF-8`, `en-US`…
    fn of(locale: &str) -> Self {
        let language = locale.split(['-', '_', '.']).next().unwrap_or_default();
        match language.eq_ignore_ascii_case("fr") {
            true => Self::French,
            false => Self::English,
        }
    }

    pub fn of_this_pc() -> Self {
        static OF_THIS_PC: LazyLock<Language> =
            LazyLock::new(|| Language::of(&sys_locale::get_locale().unwrap_or_default()));
        *OF_THIS_PC
    }

    pub fn current() -> Self {
        #[cfg(test)]
        if let Some(language) = ONLY_HERE.get() {
            return language;
        }
        match FRENCH.load(Ordering::Relaxed) {
            true => Self::French,
            false => Self::English,
        }
    }

    /// From now on, for the threads that run git as well: they word their own errors.
    pub fn speak(self) {
        FRENCH.store(self == Self::French, Ordering::Relaxed);
    }

    /// Other tests run at the same time, in English.
    #[cfg(test)]
    pub fn speak_here<R>(self, body: impl FnOnce() -> R) -> R {
        let before = ONLY_HERE.replace(Some(self));
        let result = body();
        ONLY_HERE.set(before);
        result
    }
}

pub fn tr(english: &'static str, french: &'static str) -> &'static str {
    match Language::current() {
        Language::English => english,
        Language::French => french,
    }
}

/// `tr` for sentences with values in them, written as for `format!`.
#[macro_export]
macro_rules! trf {
    ($english:literal, $french:literal $(, $value:expr)* $(,)?) => {
        match $crate::text::Language::current() {
            $crate::text::Language::English => format!($english $(, $value)*),
            $crate::text::Language::French => format!($french $(, $value)*),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn french_for_every_french_locale_english_for_the_rest() {
        for locale in ["fr", "fr-FR", "fr_CA.UTF-8", "FR"] {
            assert_eq!(Language::of(locale), Language::French, "{locale}");
        }
        for locale in ["", "C", "en-US", "de_DE.UTF-8", "fro"] {
            assert_eq!(Language::of(locale), Language::English, "{locale}");
        }
    }

    #[test]
    fn sentences_follow_the_language() {
        let said = |n: u32| (tr("Close", "Fermer"), trf!("{n} of {}", "{n} sur {}", 3));
        assert_eq!(said(1), ("Close", "1 of 3".to_owned()));
        Language::French.speak_here(|| assert_eq!(said(1), ("Fermer", "1 sur 3".to_owned())));
    }
}
