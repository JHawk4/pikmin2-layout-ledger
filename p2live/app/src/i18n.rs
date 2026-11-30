//! The interface's language: English or Japanese, chosen per profile (the game's own language is
//! a separate setting). Every user-visible string sits in the code with its Japanese next to it:
//!
//! ```ignore
//! tr!("Setup", "セットアップ")                          // -> &'static str
//! trf!("press A in {t:.1} s", "あと {t:.1} 秒で A")     // -> String, as format! would
//! trf!("{} of 30", "30 個中 {} 個", n)
//! ```
//!
//! Both literals go through `format!`, so both are checked by the compiler, and inline captures
//! (`{t:.1}`) work because the literals come from the call site. Log lines and debug output stay
//! in English.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiLang {
    #[default]
    En,
    Ja,
}

impl UiLang {
    pub const ALL: [UiLang; 2] = [UiLang::En, UiLang::Ja];
    /// Each language's own name (shown the same in both).
    pub fn label(self) -> &'static str {
        match self {
            UiLang::En => "English",
            UiLang::Ja => "日本語",
        }
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);
/// A font with kana and kanji was found on this system.
static JA_FONT: AtomicBool = AtomicBool::new(false);

pub fn set(l: UiLang) {
    LANG.store(l as u8, Ordering::Relaxed);
}

pub fn get() -> UiLang {
    if ja() { UiLang::Ja } else { UiLang::En }
}

pub fn ja() -> bool {
    LANG.load(Ordering::Relaxed) == UiLang::Ja as u8
}

pub fn set_ja_font(found: bool) {
    JA_FONT.store(found, Ordering::Relaxed);
}

pub fn ja_font() -> bool {
    JA_FONT.load(Ordering::Relaxed)
}

/// A fixed string in the interface's language.
macro_rules! tr {
    ($en:literal, $ja:literal $(,)?) => {
        if $crate::i18n::ja() { $ja } else { $en }
    };
}

/// A formatted string in the interface's language (both literals are `format!` strings).
macro_rules! trf {
    ($en:literal, $ja:literal $(,)?) => {
        if $crate::i18n::ja() { format!($ja) } else { format!($en) }
    };
    ($en:literal, $ja:literal, $($args:tt)+) => {
        if $crate::i18n::ja() { format!($ja, $($args)+) } else { format!($en, $($args)+) }
    };
}

pub(crate) use {tr, trf};

/// The detector's confidence word ("high", "medium", "low", as stored) for display.
pub fn confidence(c: &str) -> &str {
    if !ja() {
        return c;
    }
    match c {
        "high" => "高",
        "medium" => "中",
        "low" => "低",
        "none" => "なし",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_by_language() {
        // (the language is one global: this test is the only one that sets it)
        set(UiLang::En);
        let t = 1.25;
        assert_eq!(tr!("Setup", "セットアップ"), "Setup");
        assert_eq!(trf!("in {t:.1} s", "あと {t:.1} 秒"), "in 1.2 s");
        set(UiLang::Ja);
        assert_eq!(tr!("Setup", "セットアップ"), "セットアップ");
        assert_eq!(trf!("in {t:.1} s", "あと {t:.1} 秒"), "あと 1.2 秒");
        assert_eq!(trf!("{} of {}", "{1} 個中 {0} 個", 3, 30), "30 個中 3 個");
        assert_eq!(confidence("high"), "高");
        set(UiLang::En);
        assert_eq!(confidence("high"), "high");
    }
}
