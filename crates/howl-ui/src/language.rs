//! The language the apps speak: 中文 or English, as the user picks it in
//! the settings, else the system's. Every word of `strings` reads it as it
//! shows, so what shows a word follows a change at once, in every window.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::path::{Path, PathBuf};

use nsh_core::element::{IntoProp, IntoReactive, Reactive};
use nsh_core::platform::Locale;
use nsh_core::prelude::*;

/// A language the apps speak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// What a system whose first language is `tag` (BCP 47, `zh-Hant-TW`)
    /// gets: Chinese for any Chinese, else English.
    pub fn of_tag(tag: &str) -> Lang {
        let language = tag.split(['-', '_']).next().unwrap_or_default();
        if language.eq_ignore_ascii_case("zh") {
            Lang::Zh
        } else {
            Lang::En
        }
    }

    /// The locale NSH's own text (the system's menus, a field's edit menu)
    /// takes while the user picked this language.
    fn locale(self) -> Locale {
        let tag = match self {
            Lang::Zh => "zh-Hans-CN",
            Lang::En => "en-US",
        };
        Locale::parse(tag).unwrap_or(Locale::EN_US)
    }
}

/// The language the user picks; `System` follows the system's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    System,
    Chinese,
    English,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::System, Language::Chinese, Language::English];

    /// The word it is saved as.
    pub fn key(self) -> &'static str {
        match self {
            Language::System => "system",
            Language::Chinese => "zh",
            Language::English => "en",
        }
    }

    pub fn from_key(key: &str) -> Option<Language> {
        Language::ALL.into_iter().find(|l| l.key() == key.trim())
    }

    /// The language it shows, with `system` the system's.
    pub fn lang(self, system: Lang) -> Lang {
        match self {
            Language::System => system,
            Language::Chinese => Lang::Zh,
            Language::English => Lang::En,
        }
    }
}

thread_local! {
    /// The user's pick and the file that keeps it, on the app's thread,
    /// as `theme` keeps the look: every word reads it.
    // Clippy misreads a const initializer on Android, whose TLS is
    // emulated: so here and on `ALONE`.
    #[allow(clippy::missing_const_for_thread_local)]
    static PICK: RefCell<Option<(Signal<Language>, PathBuf)>> = const { RefCell::new(None) };
    /// The language where no engine runs: howl-ui's own unit tests, which
    /// speak Chinese unless they say otherwise.
    #[allow(clippy::missing_const_for_thread_local)]
    static ALONE: Cell<Lang> = const { Cell::new(Lang::Zh) };
}

/// Shows the pick kept beside the client's files in `dir`, else follows
/// the system. The app calls it once, before it mounts.
pub fn start_pick(dir: &Path) {
    let file = dir.join("language");
    let kept = std::fs::read_to_string(&file)
        .ok()
        .and_then(|k| Language::from_key(&k))
        .unwrap_or_default();
    PICK.set(Some((signal(kept), file)));
    chrome(kept);
}

/// The user's pick; `System` before the app starts it.
pub fn picked() -> Language {
    let pick = PICK.with_borrow(|p| p.as_ref().map(|(s, _)| *s));
    pick.map_or_else(Language::default, |s| s.get())
}

/// Shows `to` in every view and keeps it. A pick that fails to save still
/// shows; the next start shows the old one.
pub fn pick(to: Language) {
    let kept = PICK.with_borrow(|p| p.clone());
    if let Some((s, file)) = kept {
        s.set(to);
        let _ = std::fs::write(file, to.key());
    }
    chrome(to);
}

/// NSH's own text takes the pick too; `System` gives the system's back.
fn chrome(pick: Language) {
    if try_os().is_none() {
        return;
    }
    let locale = match pick {
        Language::System => None,
        Language::Chinese => Some(Lang::Zh.locale()),
        Language::English => Some(Lang::En.locale()),
    };
    nsh_core::i18n::set_locale(locale);
}

/// The language the apps speak now. Read in a view, an effect or a
/// `computed`, it subscribes to the pick and to the system's languages.
pub fn shown() -> Lang {
    picked().lang(system())
}

/// The system's language: its first preferred one.
fn system() -> Lang {
    if try_os().is_none() {
        return ALONE.get();
    }
    Lang::of_tag(locale_settings().languages.first().as_str())
}

/// Where no engine runs, speaks `lang` on this thread: for howl-ui's tests
/// of the words.
#[cfg(test)]
pub(crate) fn speak_alone(lang: Lang) {
    ALONE.set(lang);
}

/// A word of the apps in each language. A view given one shows it in the
/// language shown now and follows a change.
/// `Word::default()` is no word: empty in both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Word {
    zh: &'static str,
    en: &'static str,
}

impl Word {
    pub const fn new(zh: &'static str, en: &'static str) -> Word {
        Word { zh, en }
    }

    /// The word in the language shown now. Read in a view, an effect or a
    /// `computed`, it subscribes.
    pub fn get(self) -> &'static str {
        self.of(shown())
    }

    /// The word in `lang`.
    pub fn of(self, lang: Lang) -> &'static str {
        match lang {
            Lang::Zh => self.zh,
            Lang::En => self.en,
        }
    }
}

impl fmt::Display for Word {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.get())
    }
}

/// A word equals the text it reads as now: what a test compares.
impl PartialEq<&str> for Word {
    fn eq(&self, other: &&str) -> bool {
        self.get() == *other
    }
}

impl PartialEq<Word> for &str {
    fn eq(&self, other: &Word) -> bool {
        *self == other.get()
    }
}

impl PartialEq<String> for Word {
    fn eq(&self, other: &String) -> bool {
        self.get() == other
    }
}

impl PartialEq<Word> for String {
    fn eq(&self, other: &Word) -> bool {
        self == other.get()
    }
}

impl IntoReactive<SharedString> for Word {
    fn into_reactive(self) -> Reactive<SharedString> {
        (move || self.get()).into_reactive()
    }
}

impl IntoReactive<String> for Word {
    fn into_reactive(self) -> Reactive<String> {
        (move || self.get()).into_reactive()
    }
}

impl IntoReactive<Option<SharedString>> for Word {
    fn into_reactive(self) -> Reactive<Option<SharedString>> {
        (move || Some(SharedString::from(self.get()))).into_reactive()
    }
}

/// How a word is a component's prop (`IntoProp`): bound, so the prop
/// follows the language like a view's text does. NSH infers the marker.
#[doc(hidden)]
pub struct WordProp(());

impl IntoProp<Option<SharedString>, WordProp> for Word {
    fn into_prop(self) -> Reactive<Option<SharedString>> {
        self.into_reactive()
    }
}

impl IntoProp<SharedString, WordProp> for Word {
    fn into_prop(self) -> Reactive<SharedString> {
        self.into_reactive()
    }
}

impl IntoProp<String, WordProp> for Word {
    fn into_prop(self) -> Reactive<String> {
        self.into_reactive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_chinese_system_speaks_chinese_and_every_other_english() {
        for tag in ["zh", "zh-CN", "zh-Hans-CN", "zh-Hant-TW", "zh_HK", "ZH-SG"] {
            assert_eq!(Lang::of_tag(tag), Lang::Zh, "{tag}");
        }
        for tag in ["en-US", "en", "ja-JP", "fr", "", "zu"] {
            assert_eq!(Lang::of_tag(tag), Lang::En, "{tag}");
        }
        assert_eq!(Language::default(), Language::System);
        assert_eq!(Language::System.lang(Lang::Zh), Lang::Zh);
        assert_eq!(Language::System.lang(Lang::En), Lang::En);
        assert_eq!(Language::English.lang(Lang::Zh), Lang::En);
        assert_eq!(Language::Chinese.lang(Lang::En), Lang::Zh);
        for l in Language::ALL {
            assert_eq!(Language::from_key(l.key()), Some(l));
        }
        assert_eq!(Language::from_key("de"), None);
    }
}
