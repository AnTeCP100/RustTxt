//! UI language. Source strings are Traditional Chinese and double as lookup keys:
//! `tr("開啟")` gives the current language's text, or the key itself when untranslated.
//! `trf!("已儲存 ({ms} ms)", ms = t)` fills named `{placeholders}` after translating.
//! Add a language: a table file like `en.rs`, a `Lang` variant, and a line in `table`.

mod en;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// Choices for the settings dialog, each named in its own language
    pub const ALL: [(Lang, &'static str); 2] = [(Lang::Zh, "繁體中文"), (Lang::En, "English (US)")];

    /// Value stored in bigedit.ini
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-TW",
            Lang::En => "en-US",
        }
    }

    pub fn from_code(s: &str) -> Option<Lang> {
        Lang::ALL.iter().map(|&(l, _)| l).find(|l| l.code().eq_ignore_ascii_case(s))
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set(l: Lang) {
    CURRENT.store(l as u8, Ordering::Relaxed);
}

pub fn current() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Zh,
    }
}

/// Setting value to language: "auto" (or anything unknown) follows the Windows display language
pub fn resolve(setting: &str) -> Lang {
    Lang::from_code(setting).unwrap_or_else(system)
}

/// Windows display language: Chinese gets Chinese, everything else English
#[cfg(windows)]
fn system() -> Lang {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    const LANG_CHINESE: u16 = 0x04;
    // SAFETY: plain query
    let id = unsafe { GetUserDefaultUILanguage() };
    if id & 0x3ff == LANG_CHINESE { Lang::Zh } else { Lang::En }
}

#[cfg(not(windows))]
fn system() -> Lang {
    let v = std::env::var("LANG").unwrap_or_default();
    if v.starts_with("zh") { Lang::Zh } else { Lang::En }
}

fn table(l: Lang) -> Option<&'static HashMap<&'static str, &'static str>> {
    static EN: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    match l {
        Lang::Zh => None,
        Lang::En => Some(EN.get_or_init(|| en::TABLE.iter().copied().collect())),
    }
}

/// Text for the current language; the key itself if untranslated
pub fn tr(zh: &'static str) -> &'static str {
    tr_in(current(), zh)
}

fn tr_in(l: Lang, zh: &'static str) -> &'static str {
    table(l).and_then(|t| t.get(zh).copied()).unwrap_or(zh)
}

/// Marks a string for translation where `tr` cannot run (consts, tables); translate it with `tr` where it is used
pub const fn n_(zh: &'static str) -> &'static str {
    zh
}

/// Translate, then replace each `{name}` with the given value's Display text
#[macro_export]
macro_rules! trf {
    ($zh:literal $(, $k:ident = $v:expr)* $(,)?) => {{
        #[allow(unused_mut)]
        let mut s = $crate::i18n::tr($zh).to_string();
        $( s = s.replace(concat!("{", stringify!($k), "}"), &($v).to_string()); )*
        s
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    /// String literals passed to tr( / trf!( / n_( in the sources (Rust escapes resolved)
    fn marked_strings() -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
        while let Some(p) = stack.pop() {
            if p.is_dir() {
                stack.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if p.extension().is_none_or(|e| e != "rs") || p.ends_with("i18n/mod.rs") || p.parent().is_some_and(|d| d.ends_with("i18n")) {
                continue;
            }
            let src = std::fs::read_to_string(&p).unwrap();
            for marker in ["tr(", "trf!(", "n_("] {
                for (i, _) in src.match_indices(marker) {
                    // Skip identifiers that merely end in the marker (e.g. "attr(")
                    if src[..i].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    // The literal may start on the next line (multi-line trf!)
                    let Some(body) = src[i + marker.len()..].trim_start().strip_prefix('"') else { continue };
                    let mut s = String::new();
                    let mut chars = body.chars();
                    while let Some(c) = chars.next() {
                        match c {
                            '"' => break,
                            '\\' => match chars.next() {
                                Some('n') => s.push('\n'),
                                Some('t') => s.push('\t'),
                                Some(o) => s.push(o),
                                None => break,
                            },
                            c => s.push(c),
                        }
                    }
                    out.push((s, p.display().to_string()));
                }
            }
        }
        out
    }

    #[test]
    fn every_marked_string_has_english() {
        let en: HashMap<&str, &str> = en::TABLE.iter().copied().collect();
        let missing: Vec<String> = marked_strings()
            .into_iter()
            .filter(|(s, _)| !en.contains_key(s.as_str()))
            .map(|(s, f)| format!("{f}: {s:?}"))
            .collect();
        assert!(missing.is_empty(), "{} strings without English:\n{}", missing.len(), missing.join("\n"));
    }

    #[test]
    fn english_keeps_placeholders_and_has_no_stale_entries() {
        let used: std::collections::HashSet<String> = marked_strings().into_iter().map(|(s, _)| s).collect();
        let ph = |s: &str| {
            let mut v: Vec<String> = s.split('{').skip(1).filter_map(|p| p.split_once('}').map(|(k, _)| k.to_string())).collect();
            v.sort();
            v
        };
        let mut seen = std::collections::HashSet::new();
        for (zh, en) in en::TABLE {
            assert!(seen.insert(*zh), "duplicate key {zh:?}");
            assert_eq!(ph(zh), ph(en), "placeholders differ: {zh:?} / {en:?}");
            assert!(used.contains(*zh), "unused key {zh:?}");
        }
    }

    #[test]
    fn lookup_and_fill() {
        // No set(): other tests compare Chinese messages and run in parallel
        assert_eq!(tr_in(Lang::En, "不存在的字串"), "不存在的字串");
        assert_eq!(tr_in(Lang::En, en::TABLE[0].0), en::TABLE[0].1);
        assert_eq!(crate::trf!("{a} 與 {b}", a = 1, b = "x"), "1 與 x");
        assert_eq!(resolve("en-US"), Lang::En);
        assert_eq!(resolve("zh-tw"), Lang::Zh);
    }
}
