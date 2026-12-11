//! Language of human-facing text (report output, error messages, reasons). JSON structure, codes
//! and exit codes do not depend on it. Default English; `--lang` / `DAIGO_LANG` select Japanese.

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Ja,
}

pub const ALL: [Lang; 2] = [Lang::En, Lang::Ja];

static LANG: AtomicU8 = AtomicU8::new(0);

impl Lang {
    pub fn parse(s: &str) -> Option<Lang> {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" => Some(Lang::En),
            "ja" => Some(Lang::Ja),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Ja => "ja",
        }
    }
}

pub fn set(l: Lang) {
    LANG.store(l as u8, Ordering::Relaxed);
}

pub fn get() -> Lang {
    if LANG.load(Ordering::Relaxed) == Lang::Ja as u8 {
        Lang::Ja
    } else {
        Lang::En
    }
}

pub fn is_ja() -> bool {
    get() == Lang::Ja
}

/// Runs `f` with `l` as the language, then restores the previous one.
pub fn with<T>(l: Lang, f: impl FnOnce() -> T) -> T {
    let old = get();
    set(l);
    let r = f();
    set(old);
    r
}

/// The text for the current language.
pub fn ls(en: &'static str, ja: &'static str) -> &'static str {
    if is_ja() {
        ja
    } else {
        en
    }
}

/// `format!` in the current language: `l!("en {x}" / "ja {x}", args...)`.
#[macro_export]
macro_rules! l {
    ($en:literal / $ja:literal $(, $a:expr)* $(,)?) => {
        if $crate::lang::is_ja() { format!($ja $(, $a)*) } else { format!($en $(, $a)*) }
    };
}

/// `anyhow::bail!` in the current language.
#[macro_export]
macro_rules! tbail {
    ($en:literal / $ja:literal $(, $a:expr)* $(,)?) => {
        return Err(::anyhow::anyhow!($crate::l!($en / $ja $(, $a)*)))
    };
}

/// `anyhow::anyhow!` in the current language.
#[macro_export]
macro_rules! tanyhow {
    ($en:literal / $ja:literal $(, $a:expr)* $(,)?) => {
        ::anyhow::anyhow!($crate::l!($en / $ja $(, $a)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_by_default() {
        // other tests run in parallel: do not switch the global language here
        let x = 3;
        assert_eq!(l!("{x} items" / "{x} 件"), "3 items");
        assert_eq!(ls("yes", "はい"), "yes");
        assert_eq!(Lang::parse("JA"), Some(Lang::Ja));
        assert_eq!(Lang::parse("de"), None);
    }
}
