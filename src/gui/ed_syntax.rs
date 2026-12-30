//! Syntax highlighting of editor-mode tabs (syntect: same syntaxes and themes as compare mode).
//!
//! - A background thread parses from the top and saves the parse state every STEP lines.
//! - The UI thread colors the visible lines from the nearest saved state and caches them.
//! - An edit drops states and colors from the changed line on; the thread restarts after a short pause.
//! - Lines follow the editor's rules (CR, LF, CRLF), so line numbers match the view.

use super::syntax::{self, LineColors};
use eframe::egui;
use ropey::Rope;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference};

/// Files above this size are not highlighted unless turned on for the tab
pub(crate) const AUTO_MAX: u64 = 5 << 20;
/// Files above this size are never highlighted
pub(crate) const HARD_MAX: u64 = 10 << 20;
/// Lines between saved parse states
const STEP: usize = 16;
/// The UI thread parses at most this far past the last saved state; beyond, it waits for the thread
const UI_MAX_GAP: usize = 400;
/// Longer lines are not highlighted
const MAX_LINE: usize = 4096;
/// Pause after an edit before the thread restarts
const RESTART_DELAY: Duration = Duration::from_millis(300);

type State = (ParseState, HighlightState);

struct Shared {
    /// states[k]: state before line k * STEP
    states: Mutex<Vec<State>>,
    /// Bumped to stop the running thread
    gen: AtomicU64,
}

pub(crate) struct EdSyntax {
    syntax: &'static SyntaxReference,
    /// File name the syntax was chosen for (Save As may change it)
    pub name: String,
    dark: bool,
    shared: Arc<Shared>,
    /// Colors of visible lines
    lines: HashMap<u64, LineColors>,
    /// Thread restart waiting for the edit pause
    restart: Option<(Instant, Rope)>,
}

/// Highlighting state of a tab
#[derive(Default)]
pub(crate) enum TabSyntax {
    #[default]
    Off,
    /// No syntax for this file name
    NoLang(String),
    On(Box<EdSyntax>),
}

impl EdSyntax {
    pub fn new(syntax: &'static SyntaxReference, name: String, dark: bool, rope: Rope) -> Self {
        let s = EdSyntax {
            syntax,
            name,
            dark,
            shared: Arc::new(Shared { states: Mutex::new(Vec::new()), gen: AtomicU64::new(0) }),
            lines: HashMap::new(),
            restart: None,
        };
        s.spawn(rope);
        s
    }

    pub fn lang(&self) -> &str {
        &self.syntax.name
    }

    fn spawn(&self, rope: Rope) {
        let gen = self.shared.gen.fetch_add(1, Ordering::SeqCst) + 1;
        let (shared, syntax, dark) = (self.shared.clone(), self.syntax, self.dark);
        std::thread::spawn(move || worker(&shared, gen, syntax, dark, &rope));
    }

    /// Text changed from line `from` on: drop later states and colors, restart the thread after a pause
    pub fn edited(&mut self, from: usize, rope: Rope) {
        {
            let mut st = self.shared.states.lock().unwrap();
            st.truncate(from / STEP + 1);
            // Under the lock: the old thread cannot push a stale state after the truncation
            self.shared.gen.fetch_add(1, Ordering::SeqCst);
        }
        self.lines.retain(|&l, _| (l as usize) < from);
        self.restart = Some((Instant::now() + RESTART_DELAY, rope));
    }

    /// Light / dark theme; switching recolors everything
    pub fn set_dark(&mut self, dark: bool, rope: &Rope) {
        if dark != self.dark {
            self.dark = dark;
            self.shared.states.lock().unwrap().clear();
            self.lines.clear();
            self.restart = None;
            self.spawn(rope.clone());
        }
    }

    /// Restart the thread once the edit pause is over; returns the time left
    pub fn pump(&mut self) -> Option<Duration> {
        let (at, _) = self.restart.as_ref()?;
        let left = at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let (_, rope) = self.restart.take().unwrap();
            self.spawn(rope);
            return None;
        }
        Some(left)
    }

    /// Color lines in range from the nearest saved state. false: the thread has not got there yet
    pub fn prepare(&mut self, rope: &Rope, range: Range<u64>) -> bool {
        let n = rope.len_lines();
        let (start, end) = ((range.start as usize).min(n), (range.end as usize).min(n));
        let Some(first) = (start..end).find(|&l| !self.lines.contains_key(&(l as u64))) else {
            return true;
        };
        let saved = {
            let st = self.shared.states.lock().unwrap();
            let k = (first / STEP).min(st.len().saturating_sub(1));
            st.get(k).filter(|_| first - k * STEP <= UI_MAX_GAP).map(|s| (k, s.clone()))
        };
        let Some((k, (mut ps, mut hs))) = saved else { return false };
        let ss = syntax::syntaxes();
        let hl = Highlighter::new(syntax::theme(self.dark));
        let mut buf = String::new();
        for l in k * STEP..end {
            let content = line_text(rope, l, &mut buf);
            let ops = ps.parse_line(&buf, ss).unwrap_or_default();
            if l >= first && !self.lines.contains_key(&(l as u64)) {
                let colors = syntax::line_colors(&mut hs, &ops, &buf, content, &hl);
                self.lines.insert(l as u64, colors);
            } else {
                HighlightIterator::new(&mut hs, &ops, &buf, &hl).for_each(drop);
            }
        }
        true
    }

    pub fn line(&self, l: u64) -> Option<&[(Range<usize>, egui::Color32)]> {
        self.lines.get(&l).map(Vec::as_slice)
    }
}

impl super::text_view::Decor for EdSyntax {
    fn line(&self, _: u64) -> Option<super::text_view::LineDeco<'_>> {
        None
    }
    fn gap_above(&self, _: u64) -> Option<egui::Color32> {
        None
    }
    fn fg(&self, l: u64) -> Option<&[(Range<usize>, egui::Color32)]> {
        self.line(l)
    }
}

/// Bring a tab's highlighting in line with `wanted`, its file name, the theme and the latest edits
pub(crate) fn update(slot: &mut TabSyntax, wanted: bool, d: &mut crate::core::rope_doc::EdDoc, dark: bool) {
    let changed = d.take_changed_from();
    if !wanted {
        *slot = TabSyntax::Off;
        return;
    }
    match slot {
        TabSyntax::On(s) if s.name == d.name => {
            s.set_dark(dark, d.rope());
            if let Some(from) = changed {
                let rope = d.rope();
                // From the line before: a new LF after a CR merges two lines
                let l = rope.byte_to_line((from.saturating_sub(1) as usize).min(rope.len_bytes()));
                s.edited(l, rope.clone());
            }
            return;
        }
        TabSyntax::NoLang(n) if *n == d.name => return,
        _ => {}
    }
    *slot = match syntax::find(&d.name) {
        Some(r) => TabSyntax::On(Box::new(EdSyntax::new(r, d.name.clone(), dark, d.rope().clone()))),
        None => TabSyntax::NoLang(d.name.clone()),
    };
}

impl Drop for EdSyntax {
    fn drop(&mut self) {
        // Stops the thread at its next line
        self.shared.gen.fetch_add(1, Ordering::SeqCst);
    }
}

/// Line l with its break replaced by "\n" (the syntaxes expect it); returns the content length
fn line_text(rope: &Rope, l: usize, buf: &mut String) -> usize {
    buf.clear();
    for c in rope.line(l).chunks() {
        buf.push_str(c);
    }
    let content = buf.trim_end_matches(['\r', '\n']).len();
    buf.truncate(content);
    let content = if content > MAX_LINE {
        buf.clear();
        0
    } else {
        content
    };
    buf.push('\n');
    content
}

/// Parse from the last saved state to the end, saving a state every STEP lines
fn worker(shared: &Shared, gen: u64, syntax: &'static SyntaxReference, dark: bool, rope: &Rope) {
    let ss = syntax::syntaxes();
    let hl = Highlighter::new(syntax::theme(dark));
    let (mut l, mut ps, mut hs) = {
        let mut st = shared.states.lock().unwrap();
        if shared.gen.load(Ordering::SeqCst) != gen {
            return;
        }
        if st.is_empty() {
            st.push((ParseState::new(syntax), HighlightState::new(&hl, ScopeStack::new())));
        }
        let k = st.len() - 1;
        let (ps, hs) = st[k].clone();
        (k * STEP, ps, hs)
    };
    let n = rope.len_lines();
    let mut buf = String::new();
    while l < n {
        if shared.gen.load(Ordering::Relaxed) != gen {
            return;
        }
        line_text(rope, l, &mut buf);
        let ops = ps.parse_line(&buf, ss).unwrap_or_default();
        HighlightIterator::new(&mut hs, &ops, &buf, &hl).for_each(drop);
        l += 1;
        if l % STEP == 0 {
            let mut st = shared.states.lock().unwrap();
            if shared.gen.load(Ordering::SeqCst) != gen || st.len() != l / STEP {
                return;
            }
            st.push((ps.clone(), hs.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(s: &mut EdSyntax, rope: &Rope, range: Range<u64>) {
        let t = Instant::now();
        while !s.prepare(rope, range.clone()) {
            s.pump();
            assert!(t.elapsed() < Duration::from_secs(20), "highlighting did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn colors(s: &EdSyntax, l: u64) -> usize {
        s.line(l).map_or(0, |c| c.iter().map(|x| x.1).collect::<std::collections::HashSet<_>>().len())
    }

    #[test]
    fn highlights_far_lines_and_follows_edits() {
        // CR-only line breaks: lines must match the editor's numbering
        let text: String = (0..3000).map(|i| format!("let x{i} = \"s\"; // c\r")).collect();
        let mut rope = Rope::from_str(&text);
        let mut s = EdSyntax::new(syntax::find("a.rs").unwrap(), "a.rs".into(), false, rope.clone());
        wait_for(&mut s, &rope, 2900..2910);
        assert!(colors(&s, 2905) >= 3, "keyword, string, comment");
        let len = "let x2905 = \"s\"; // c".len();
        assert!(s.line(2905).unwrap().iter().all(|(r, _)| r.end <= len));
        // Open a block comment on line 100: later lines become one color
        let at = rope.line_to_char(100);
        rope.insert(at, "/* ");
        s.edited(100, rope.clone());
        assert!(s.line(2905).is_none());
        wait_for(&mut s, &rope, 2900..2910);
        assert_eq!(colors(&s, 2905), 1, "inside the block comment");
    }
}
