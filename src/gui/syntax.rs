//! Syntax highlighting of compare panes (syntect).
//!
//! - Parse state is kept every STEP lines; lines are highlighted on demand near the view, within a time budget
//!   per frame, so large files never block the UI.
//! - After an edit, states and colors from the first changed line on are dropped and rebuilt as needed.
//! - Only text colors are used: the diff colors stay as backgrounds.

use eframe::egui::Color32;
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter, ThemeSet};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// Lines between saved parse states
const STEP: usize = 64;
/// Longer lines are not highlighted (minified code would be slow)
const MAX_LINE: usize = 4096;

pub(crate) fn syntaxes() -> &'static SyntaxSet {
    static S: OnceLock<SyntaxSet> = OnceLock::new();
    S.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn themes() -> &'static ThemeSet {
    static T: OnceLock<ThemeSet> = OnceLock::new();
    T.get_or_init(|| syntect::dumps::from_binary(include_bytes!("../../assets/themes.themedump")))
}

pub(crate) fn theme(dark: bool) -> &'static syntect::highlighting::Theme {
    &themes().themes[if dark { "dark" } else { "light" }]
}

/// Colors of one parsed line; `content` = bytes before the line break (0 = too long, no colors)
pub(crate) fn line_colors(hs: &mut HighlightState, ops: &[(usize, syntect::parsing::ScopeStackOp)], line: &str, content: usize, hl: &Highlighter) -> LineColors {
    let mut colors = LineColors::new();
    let mut at = 0;
    for (style, piece) in HighlightIterator::new(hs, ops, line, hl) {
        let r = at..(at + piece.len()).min(content);
        at += piece.len();
        if r.start < r.end {
            let c = style.foreground;
            colors.push((r, Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)));
        }
    }
    colors
}

/// Text colors of one line: byte ranges within the line content
pub(crate) type LineColors = Vec<(Range<usize>, Color32)>;

pub(crate) struct Syntax {
    syntax: &'static SyntaxReference,
    dark: bool,
    text: String,
    /// Start offset of each line in text
    starts: Vec<usize>,
    /// states[k]: state before line k * STEP
    states: Vec<(ParseState, HighlightState)>,
    /// Where the last prepare ran out of time: state before that line
    resume: Option<(usize, ParseState, HighlightState)>,
    lines: HashMap<u64, LineColors>,
}

/// Syntax for a file name or title such as "main.rs" or "x.c  (revision 3)"; None for plain text
pub(crate) fn find(name: &str) -> Option<&'static SyntaxReference> {
    let name = name.split_whitespace().next()?;
    let p = Path::new(name);
    let ss = syntaxes();
    let by_ext = p.extension().and_then(|e| ss.find_syntax_by_extension(&e.to_string_lossy()));
    let by_name = || p.file_name().and_then(|n| ss.find_syntax_by_extension(&n.to_string_lossy()));
    by_ext.or_else(by_name).filter(|s| s.name != "Plain Text")
}

impl Syntax {
    pub fn new(syntax: &'static SyntaxReference) -> Self {
        Syntax { syntax, dark: false, text: String::new(), starts: vec![0], states: Vec::new(), resume: None, lines: HashMap::new() }
    }

    pub fn name(&self) -> &str {
        &self.syntax.name
    }

    pub fn same(&self, s: &SyntaxReference) -> bool {
        std::ptr::eq(self.syntax, s)
    }

    /// New content: keeps states and colors before the first changed line
    pub fn set_text(&mut self, text: &str) {
        let same = self.text.bytes().zip(text.bytes()).take_while(|(a, b)| a == b).count();
        if same == text.len() && same == self.text.len() {
            return;
        }
        let line = self.starts.partition_point(|&s| s <= same).saturating_sub(1);
        self.states.truncate(line / STEP + 1);
        self.resume = None;
        self.lines.retain(|&l, _| (l as usize) < line);
        self.text = text.to_string();
        self.starts = std::iter::once(0).chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|i| i + 1)).collect();
        if self.starts.last() == Some(&text.len()) && text.len() > 0 {
            self.starts.pop();
        }
    }

    /// Light / dark theme; switching drops all colors
    pub fn set_dark(&mut self, dark: bool) {
        if dark != self.dark {
            self.dark = dark;
            self.states.clear();
            self.resume = None;
            self.lines.clear();
        }
    }

    fn line_text(&self, l: usize) -> &str {
        let end = self.starts.get(l + 1).copied().unwrap_or(self.text.len());
        &self.text[self.starts[l]..end]
    }

    /// Highlight lines in range (clamped to the text). Returns false when the time budget ran out first
    pub fn prepare(&mut self, range: Range<u64>, budget: Duration) -> bool {
        let n = self.starts.len();
        let (start, end) = ((range.start as usize).min(n), (range.end as usize).min(n));
        // First line still missing
        let Some(start) = (start..end).find(|&l| !self.lines.contains_key(&(l as u64))) else {
            return true;
        };
        let t0 = Instant::now();
        let theme = &themes().themes[if self.dark { "dark" } else { "light" }];
        let hl = Highlighter::new(theme);
        let ss = syntaxes();
        if self.states.is_empty() {
            self.states.push((ParseState::new(self.syntax), HighlightState::new(&hl, ScopeStack::new())));
        }
        // Resume from the last saved state at or before start, or from where the last call stopped
        let k = (start / STEP).min(self.states.len() - 1);
        let (from, mut ps, mut hs) = match self.resume.take() {
            Some((l, ps, hs)) if l > k * STEP && l <= start => (l, ps, hs),
            _ => (k * STEP, self.states[k].0.clone(), self.states[k].1.clone()),
        };
        for l in from..end {
            if l % STEP == 0 && l / STEP == self.states.len() {
                self.states.push((ps.clone(), hs.clone()));
            }
            let text = self.line_text(l);
            let line = if text.len() > MAX_LINE { "\n" } else { text };
            let ops = ps.parse_line(line, ss).unwrap_or_default();
            if l >= start && !self.lines.contains_key(&(l as u64)) {
                let content = line.trim_end_matches(['\n', '\r']).len();
                let mut colors = LineColors::new();
                let mut at = 0;
                for (style, piece) in HighlightIterator::new(&mut hs, &ops, line, &hl) {
                    let r = at..(at + piece.len()).min(content);
                    at += piece.len();
                    if r.start < r.end && text.len() <= MAX_LINE {
                        let c = style.foreground;
                        colors.push((r, Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)));
                    }
                }
                self.lines.insert(l as u64, colors);
            } else {
                // Advance the highlight state without keeping colors
                HighlightIterator::new(&mut hs, &ops, line, &hl).for_each(drop);
            }
            if t0.elapsed() > budget && l + 1 < end {
                self.resume = Some((l + 1, ps, hs));
                return false;
            }
        }
        true
    }

    pub fn line(&self, l: u64) -> Option<&[(Range<usize>, Color32)]> {
        self.lines.get(&l).map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors_of(s: &Syntax, l: u64) -> usize {
        s.line(l).map_or(0, |c| c.iter().map(|x| x.1).collect::<std::collections::HashSet<_>>().len())
    }

    #[test]
    fn finds_syntax_by_name() {
        assert_eq!(find("main.rs").unwrap().name, "Rust");
        assert_eq!(find("a.cpp").unwrap().name, "C++");
        assert_eq!(find("x.py  (revision 3)").unwrap().name, "Python");
        assert!(find("notes.txt").is_none());
        assert!(find("no_ext").is_none());
    }

    #[test]
    fn highlights_and_follows_edits() {
        let mut s = Syntax::new(find("a.rs").unwrap());
        let text: String = (0..200).map(|i| format!("let x{i} = \"s\"; // c\n")).collect();
        s.set_text(&text);
        assert!(s.prepare(150..160, Duration::from_secs(10)));
        // Keyword, string, comment: several colors; ranges stay inside the line content
        assert!(colors_of(&s, 150) >= 3);
        // A zero budget still makes progress: each call resumes where the last one stopped
        let mut z = Syntax::new(find("a.rs").unwrap());
        z.set_text(&text);
        let mut calls = 0;
        while !z.prepare(100..110, Duration::ZERO) {
            calls += 1;
            assert!(calls < 200);
        }
        assert!(colors_of(&z, 105) >= 3);
        let len = "let x150 = \"s\"; // c".len();
        assert!(s.line(150).unwrap().iter().all(|(r, _)| r.end <= len));
        assert!(s.line(10).is_none());
        assert_eq!(s.states.len(), 3);
        // Open a block comment on line 100: later lines change, earlier ones are kept
        let edited = text.replacen("let x100", "/* let x100", 1);
        s.set_text(&edited);
        assert_eq!(s.states.len(), 2);
        assert!(s.line(150).is_none());
        assert!(s.prepare(150..151, Duration::from_secs(10)));
        assert_eq!(colors_of(&s, 150), 1, "inside the block comment: one color");
    }
}
