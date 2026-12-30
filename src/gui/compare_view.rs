//! Compare mode UI: two or three text panes (A | B | C) with diff backgrounds, connecting bands, merge arrows,
//! synchronized scrolling, difference navigation and an overview bar.
//!
//! Adjacent panes are compared (A↔B, B↔C; never A↔C). With three panes, B is the base for scrolling and navigation.
//!
//! Merge mode: A = theirs | B = merge result | C = mine; A and C read-only. B starts as the automatic three-way
//! merge with conflicts holding the base lines; conflicts follow edits of B and count as resolved once their text
//! differs from the base.

use crate::i18n::tr;
use crate::trf;
use super::syntax::{self, Syntax};
use super::text_view::{Decor, LineDeco, TextView, ViewOpts};
use super::*;
use crate::compare::diff::{self, Diff, Hunk, Kind, Options};
use crate::compare::encoding::{self, Enc};
use crate::compare::file;
use crate::compare::merge;
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;

const HEADER_H: f32 = 26.0;
/// Merge-arrow column next to each pane
const ARROW_W: f32 = 20.0;
/// Connecting bands between the arrow columns
const BAND_W: f32 = 22.0;
/// Space between two panes
const GUTTER_W: f32 = ARROW_W * 2.0 + BAND_W;
const BAR_W: f32 = 16.0;
/// Smallest pane width as a fraction of the space for panes
const MIN_WIDTH: f32 = 0.1;

/// Diff state of one line against one neighbour pane
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Same,
    /// Exists only in this pane
    Only,
    Changed,
}

/// Request from a pane header
enum HeadAction {
    Enc(Enc),
    Open,
    Save,
    ReadOnly,
    Close,
}

/// Difference navigation
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Nav {
    First,
    Prev,
    Next,
    Last,
}

/// A difference: (pair, hunk index); pair k compares panes k and k+1
type DiffRef = (usize, usize);

struct Colors {
    added: Color32,
    removed: Color32,
    changed: Color32,
    changed_span: Color32,
    added_mark: Color32,
    removed_mark: Color32,
    changed_mark: Color32,
    current: Color32,
    /// Middle pane of three: differs from the left pane only / the right pane only / both
    mid_left: Color32,
    mid_right: Color32,
    mid_both: Color32,
    /// Unresolved merge conflict: line background and markers
    conflict: Color32,
    conflict_mark: Color32,
}

fn colors(dark: bool) -> Colors {
    if dark {
        Colors {
            added: Color32::from_rgb(30, 64, 38),
            removed: Color32::from_rgb(78, 34, 34),
            changed: Color32::from_rgb(34, 48, 78),
            changed_span: Color32::from_rgb(130, 96, 30),
            added_mark: Color32::from_rgb(80, 170, 90),
            removed_mark: Color32::from_rgb(200, 80, 80),
            changed_mark: Color32::from_rgb(100, 140, 220),
            current: Color32::from_rgb(230, 230, 230),
            mid_left: Color32::from_rgb(24, 62, 70),
            mid_right: Color32::from_rgb(72, 58, 26),
            mid_both: Color32::from_rgb(62, 40, 80),
            conflict: Color32::from_rgb(110, 30, 30),
            conflict_mark: Color32::from_rgb(240, 90, 90),
        }
    } else {
        Colors {
            added: Color32::from_rgb(208, 242, 208),
            removed: Color32::from_rgb(250, 214, 214),
            changed: Color32::from_rgb(218, 230, 252),
            changed_span: Color32::from_rgb(255, 205, 120),
            added_mark: Color32::from_rgb(60, 160, 70),
            removed_mark: Color32::from_rgb(210, 70, 70),
            changed_mark: Color32::from_rgb(70, 120, 210),
            current: Color32::from_rgb(40, 40, 40),
            mid_left: Color32::from_rgb(204, 238, 244),
            mid_right: Color32::from_rgb(250, 236, 200),
            mid_both: Color32::from_rgb(234, 216, 250),
            conflict: Color32::from_rgb(255, 170, 170),
            conflict_mark: Color32::from_rgb(220, 30, 30),
        }
    }
}

/// Binary compare colors: [changed byte, byte in one file only, row with a difference, overview mark]
pub(super) fn bin_colors(dark: bool) -> [Color32; 4] {
    let c = colors(dark);
    [c.changed_span, c.added, c.changed, c.changed_mark]
}

impl Colors {
    fn mark(&self, k: Kind) -> Color32 {
        match k {
            Kind::Insert => self.added_mark,
            Kind::Delete => self.removed_mark,
            _ => self.changed_mark,
        }
    }
}

pub(crate) struct Pane {
    doc: Doc,
    view: TextView,
    enc: Enc,
    /// Undecodable bytes were replaced: saving would change the file
    had_errors: bool,
    missing: bool,
    /// A file was opened in this pane; false = untitled text (compare mode starts with empty editable panes)
    opened: bool,
    /// Line marks against the left neighbour [0] and the right neighbour [1]; empty without that neighbour
    marks: [Vec<Mark>; 2],
    spans: HashMap<u64, Vec<Range<usize>>>,
    /// Gap marker above a line: lines that exist only in a neighbour belong here
    gaps: HashMap<u64, Kind>,
    /// Merge mode: line ranges of unresolved conflicts in this pane
    hot: Vec<Range<u64>>,
    /// Merge result not written yet (counts as modified even without edits)
    unsaved: bool,
    /// Shown instead of the file name (--title, svn labels)
    title: Option<String>,
    /// Syntax highlighting (None = plain text)
    syn: Option<Syntax>,
    last_top: u64,
    last_col: usize,
    /// May scroll past the end (last line up to the middle)
    overscroll: bool,
}

/// Decoration adapter for one pane
struct PaneDecor<'a> {
    marks: &'a [Vec<Mark>; 2],
    spans: &'a HashMap<u64, Vec<Range<usize>>>,
    gaps: &'a HashMap<u64, Kind>,
    hot: &'a [Range<u64>],
    syn: Option<&'a Syntax>,
    /// Middle pane of three: colored by which neighbour differs
    middle: bool,
    frame: Option<(Range<u64>, Color32)>,
    c: &'a Colors,
}

impl Decor for PaneDecor<'_> {
    fn line(&self, line: u64) -> Option<LineDeco<'_>> {
        let get = |k: usize| self.marks[k].get(line as usize).copied().unwrap_or(Mark::Same);
        let (l, r) = (get(0), get(1));
        let spans = self.spans.get(&line).map_or(&[][..], Vec::as_slice);
        if self.hot.iter().any(|h| h.contains(&line)) {
            return Some(LineDeco { bg: self.c.conflict, spans, span_bg: self.c.changed_span });
        }
        let bg = match (l, r) {
            (Mark::Same, Mark::Same) => return None,
            _ if self.middle => match (l != Mark::Same, r != Mark::Same) {
                (true, true) => self.c.mid_both,
                (true, false) => self.c.mid_left,
                _ => self.c.mid_right,
            },
            // Only here compared with the left pane = inserted; with the right pane = deleted
            (Mark::Only, _) => self.c.added,
            (_, Mark::Only) => self.c.removed,
            _ => self.c.changed,
        };
        Some(LineDeco { bg, spans, span_bg: self.c.changed_span })
    }

    fn gap_above(&self, line: u64) -> Option<Color32> {
        if self.hot.iter().any(|h| h.is_empty() && h.start == line) {
            return Some(self.c.conflict_mark);
        }
        self.gaps.get(&line).map(|k| self.c.mark(*k))
    }

    fn frame(&self) -> Option<(Range<u64>, Color32)> {
        self.frame.clone()
    }

    fn fg(&self, line: u64) -> Option<&[(Range<usize>, Color32)]> {
        self.syn?.line(line)
    }
}

impl Pane {
    fn load(path: &Path, enc: Option<Enc>) -> Result<Self, String> {
        let l = file::load_with(path, enc).map_err(|e| trf!("{v1}：{e}", v1 = path.display(), e = e))?;
        let mut doc = Doc::from_buffer(l.buf, path);
        doc.read_only = std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly());
        Ok(Pane {
            doc,
            view: TextView::default(),
            enc: l.enc,
            had_errors: l.had_errors,
            missing: l.missing,
            opened: true,
            marks: [Vec::new(), Vec::new()],
            spans: HashMap::new(),
            gaps: HashMap::new(),
            hot: Vec::new(),
            unsaved: false,
            title: None,
            syn: None,
            last_top: 0,
            last_col: 0,
            overscroll: false,
        })
    }

    fn empty() -> Self {
        let p = Path::new("");
        let mut doc = Doc::from_buffer(crate::core::buffer::Buffer::from_bytes(p, Vec::new()), p);
        doc.name = tr("（未命名）").into();
        Pane {
            doc,
            view: TextView::default(),
            enc: Enc::UTF8,
            had_errors: false,
            missing: false,
            opened: false,
            marks: [Vec::new(), Vec::new()],
            spans: HashMap::new(),
            gaps: HashMap::new(),
            hot: Vec::new(),
            unsaved: false,
            title: None,
            syn: None,
            last_top: 0,
            last_col: 0,
            overscroll: false,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.doc.buf.read(0, self.doc.buf.len())).into_owned()
    }

    /// y of the top edge of a line in the last drawn frame
    fn line_y(&self, line: u64) -> Option<f32> {
        let top = self.view.top_line(&self.doc)?;
        Some(self.view.rect.top() + (line as f32 - top as f32) * self.view.line_h)
    }

    fn cursor_line(&self) -> u64 {
        self.doc.buf.line_of(self.doc.cursor).unwrap_or(0)
    }

    fn top_line(&self) -> u64 {
        self.view.top_line(&self.doc).unwrap_or(0)
    }

    fn scroll_to(&mut self, line: u64) {
        self.view.scroll_to_line(&self.doc, line.min(self.max_top()));
        self.last_top = self.view.top;
    }

    /// Lowest top line: the last line at the bottom edge, or at the middle with overscroll
    fn max_top(&self) -> u64 {
        let n = self.doc.buf.line_count().unwrap_or(0);
        let rows = (self.view.rows as u64).max(1);
        n.saturating_sub(if self.overscroll { (rows / 2).max(1) } else { rows })
    }

    /// Start offset of a line; past the last line = end of file
    fn line_off(&self, line: u64) -> u64 {
        let b = &self.doc.buf;
        match b.line_count() {
            Some(n) if line < n => b.offset_of_line(line).unwrap_or(0),
            _ => b.len(),
        }
    }

    /// Header / window title text
    fn label(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.doc.name)
    }

    /// Untitled text is not asked about when closing
    fn dirty(&self) -> bool {
        self.opened && (self.doc.buf.is_dirty() || self.unsaved)
    }

    /// Has a file or some text: takes part in the comparison
    fn active(&self) -> bool {
        self.opened || self.doc.buf.len() > 0
    }
}

/// Yes / No message box
fn ask(level: rfd::MessageLevel, text: &str) -> bool {
    rfd::MessageDialog::new()
        .set_level(level)
        .set_title("BigEdit")
        .set_description(text)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}

/// Bytes to put in place of lines `dst` of `to` so they equal lines `src` of `from`:
/// returns the byte range to replace and the new bytes (newline style of `to`, final newline kept as in `to`)
fn merge_chunk(from: &Pane, src: Range<u64>, to: &Pane, dst: Range<u64>) -> (u64, u64, Vec<u8>) {
    let bytes = from.doc.buf.read(from.line_off(src.start), from.line_off(src.end));
    fit_chunk(bytes, from.doc.newline, to, dst)
}

/// Bytes to put in place of lines dst of to: newlines converted to the style of to (src_nl when to has none),
/// final newline kept as in to
fn fit_chunk(mut bytes: Vec<u8>, src_nl: &[u8], to: &Pane, dst: Range<u64>) -> (u64, u64, Vec<u8>) {
    let (a, b) = (to.line_off(dst.start), to.line_off(dst.end));
    // A target without any newline has no style of its own: keep the source's
    let has_nl = to.doc.buf.line_count().is_some_and(|n| n > 1);
    let nl = if has_nl { to.doc.newline } else { src_nl };
    let mixed = bytes.iter().enumerate().any(|(i, &c)| c == b'\n' && (i > 0 && bytes[i - 1] == b'\r') != (nl == b"\r\n"));
    if mixed {
        let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 16);
        for (i, &c) in bytes.iter().enumerate() {
            if c == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                continue;
            }
            if c == b'\n' {
                out.extend_from_slice(nl);
            } else {
                out.push(c);
            }
        }
        bytes = out;
    }
    if bytes.is_empty() {
        return (a, b, bytes);
    }
    let len = to.doc.buf.len();
    let ends_nl = |v: &[u8]| v.last() == Some(&b'\n');
    let strip = |v: &mut Vec<u8>| {
        if ends_nl(v) {
            v.pop();
            if v.last() == Some(&b'\r') {
                v.pop();
            }
        }
    };
    let tail_nl = len == 0 || ends_nl(&to.doc.buf.read(len - 1, len));
    if b < len {
        // Content follows: the chunk must end with a newline
        if !ends_nl(&bytes) {
            bytes.extend_from_slice(nl);
        }
    } else if a == len && len > 0 && !tail_nl {
        // Appending after a last line without newline
        let mut v = nl.to_vec();
        v.extend_from_slice(&bytes);
        bytes = v;
        strip(&mut bytes);
    } else if !tail_nl {
        // Replacing the last lines of a file without final newline
        strip(&mut bytes);
    }
    (a, b, bytes)
}

/// Diff between two adjacent panes
#[derive(Default)]
struct Pair {
    diff: Diff,
    /// Both panes have a file: the diff is valid
    open: bool,
    /// Overview bar rows: start of each hunk in merged rows (max of both sides), and the total
    merged: Vec<u64>,
    merged_total: u64,
    ms: f64,
}

impl Pair {
    fn changes(&self) -> usize {
        self.diff.hunks.iter().filter(|h| h.kind != Kind::Equal).count()
    }

    /// Map a line of side s (0 = left pane, 1 = right pane) to the other side
    fn map(&self, s: usize, line: u64) -> u64 {
        let hs = &self.diff.hunks;
        if hs.is_empty() {
            return line;
        }
        let i = hs.partition_point(|h| side(h, s).end <= line);
        let Some(h) = hs.get(i) else {
            return hs.last().map_or(0, |h| side(h, 1 - s).end);
        };
        let (src, dst) = (side(h, s), side(h, 1 - s));
        let off = line.saturating_sub(src.start);
        let n = src.end - src.start;
        let m = dst.end - dst.start;
        if n == m { dst.start + off } else { dst.start + off * m / n.max(1) }
    }

    /// Merged row of a line on side s
    fn merged_row(&self, s: usize, line: u64) -> u64 {
        let hs = &self.diff.hunks;
        let i = hs.partition_point(|h| side(h, s).end <= line);
        match (hs.get(i), self.merged.get(i)) {
            (Some(h), Some(&start)) => start + line.saturating_sub(side(h, s).start),
            _ => self.merged_total,
        }
    }
}

pub(crate) struct Compare {
    /// 2 or 3 panes
    panes: Vec<Pane>,
    /// pairs[k] compares panes k and k+1
    pairs: Vec<Pair>,
    opts: Options,
    /// Content versions the diffs were computed from
    versions: Vec<u64>,
    /// Pane with keyboard focus
    focus: usize,
    /// A binary file was opened in this pane: the app switches to binary compare
    pub bin_request: Option<(usize, PathBuf)>,
    /// Current difference and the pane cursors when it was selected; it stays current until a cursor moves
    cur: Option<DiffRef>,
    cur_cursors: Vec<u64>,
    /// Pane widths as fractions of the space for panes (sum 1)
    widths: Vec<f32>,
    merge: Option<MergeState>,
    /// Syntax highlighting on
    syntax_on: bool,
}

/// A merge conflict as currently placed
struct MConflict {
    /// Lines in B (moves with edits)
    lines: Range<u64>,
    /// Base text of the conflict: still equal = unresolved
    base: String,
    theirs: Range<u64>,
    mine: Range<u64>,
    resolved: bool,
}

struct MergeState {
    conflicts: Vec<MConflict>,
    /// Text of B at the last rediff, to follow the conflicts through edits
    b_text: String,
    /// Chunks merged automatically
    auto: usize,
    /// The result was written at least once
    saved: bool,
}

/// How to resolve a conflict
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Pick {
    Theirs,
    Mine,
    TheirsMine,
    MineTheirs,
}

fn urange(r: &Range<usize>) -> Range<u64> {
    r.start as u64..r.end as u64
}

/// Line range of a hunk on one side
fn side(h: &Hunk, s: usize) -> Range<u64> {
    let r = if s == 0 { &h.left } else { &h.right };
    r.start as u64..r.end as u64
}

/// Equal widths, or `w` cleaned up (length n, each at least MIN_WIDTH, sum 1)
fn norm_widths(w: &[f32], n: usize) -> Vec<f32> {
    if w.len() != n || w.iter().any(|x| !x.is_finite()) {
        return vec![1.0 / n as f32; n];
    }
    let v: Vec<f32> = w.iter().map(|x| x.max(MIN_WIDTH)).collect();
    let sum: f32 = v.iter().sum();
    v.iter().map(|x| x / sum).collect()
}

impl Compare {
    /// Compare 2 or 3 files
    pub fn open(paths: &[&Path], opts: Options, match_case: bool) -> Result<Self, String> {
        let panes = paths.iter().map(|p| Pane::load(p, None)).collect::<Result<Vec<_>, _>>()?;
        Ok(Self::with_panes(panes, opts, match_case))
    }

    /// Merge mode: A = theirs, B = automatic merge of base, theirs and mine (saved to out), C = mine
    pub fn merge_open(theirs: &Path, base: &Path, mine: &Path, out: &Path, opts: Options, match_case: bool) -> Result<Self, String> {
        let mut a = Pane::load(theirs, None)?;
        let mut b = Pane::load(base, None)?;
        let mut c = Pane::load(mine, None)?;
        let base_text = b.text();
        let m = merge::merge3(&base_text, &a.text(), &c.text());
        let base_lines = diff::lines(&base_text);
        let conflicts = m
            .conflicts
            .iter()
            .map(|k| MConflict {
                lines: urange(&k.merged),
                base: base_lines[k.base.clone()].concat(),
                theirs: urange(&k.theirs),
                mine: urange(&k.mine),
                resolved: false,
            })
            .collect();
        // B keeps the base encoding; it is written to out
        let nl = b.doc.newline;
        let mut buf = crate::core::buffer::Buffer::from_bytes(out, m.text.into_bytes());
        buf.wait_index();
        b.doc = Doc::from_buffer(buf, out);
        if b.doc.buf.line_count().is_some_and(|n| n <= 1) {
            b.doc.newline = nl;
        }
        b.missing = false;
        b.unsaved = true;
        a.doc.read_only = true;
        c.doc.read_only = true;
        let mut cmp = Self::with_panes(vec![a, b, c], opts, match_case);
        cmp.merge = Some(MergeState { conflicts, b_text: cmp.panes[1].text(), auto: m.auto, saved: false });
        cmp.rediff();
        cmp.focus = 1;
        for (s, p) in cmp.panes.iter_mut().enumerate() {
            p.view.focus = s == 1;
        }
        cmp.conflict_nav(true);
        Ok(cmp)
    }

    /// Pick each pane's syntax from its title or file name; panes without one (temp files such as
    /// "x.c.r12") use the syntax of another pane
    fn assign_syntax(&mut self) {
        let found: Vec<_> = self
            .panes
            .iter()
            .map(|p| if p.opened { p.title.as_deref().and_then(syntax::find).or_else(|| syntax::find(&p.doc.name)) } else { None })
            .collect();
        let fallback = found.iter().flatten().next().copied();
        for (p, f) in self.panes.iter_mut().zip(found) {
            match f.or(fallback) {
                Some(r) if p.syn.as_ref().is_some_and(|s| s.same(r)) => {}
                Some(r) => p.syn = Some(Syntax::new(r)),
                None => p.syn = None,
            }
        }
    }

    pub fn set_syntax(&mut self, on: bool) {
        self.syntax_on = on;
    }

    /// Language of the focused pane, e.g. "Rust"
    pub fn syntax_name(&self) -> Option<&str> {
        self.panes[self.focus].syn.as_ref().map(Syntax::name)
    }

    /// Titles shown instead of the file names (None keeps the name)
    pub fn set_titles(&mut self, titles: &[Option<String>]) {
        for (p, t) in self.panes.iter_mut().zip(titles) {
            if let Some(t) = t.as_ref().filter(|t| !t.is_empty()) {
                p.title = Some(t.clone());
            }
        }
        self.assign_syntax();
        self.rediff();
    }

    pub fn is_merge(&self) -> bool {
        self.merge.is_some()
    }

    /// Merge mode: the result was written at least once
    pub fn merge_saved(&self) -> bool {
        self.merge.as_ref().is_some_and(|m| m.saved)
    }

    /// (conflicts, resolved)
    pub fn conflict_counts(&self) -> (usize, usize) {
        self.merge.as_ref().map_or((0, 0), |m| (m.conflicts.len(), m.conflicts.iter().filter(|k| k.resolved).count()))
    }

    /// "衝突 3 / 已解決 1" plus the automatic merges
    pub fn merge_status(&self) -> String {
        let Some(m) = &self.merge else { return String::new() };
        let (n, done) = self.conflict_counts();
        let mut s = if n == 0 { tr("沒有衝突").to_string() } else { trf!("衝突 {n} / 已解決 {done}", n = n, done = done) };
        s.push_str(&trf!("（自動合併 {auto} 處）", auto = m.auto));
        s
    }

    /// Conflict at the cursor of B (or at the mapped cursor of the focused pane)
    fn conflict_at_cursor(&self) -> Option<usize> {
        let m = self.merge.as_ref()?;
        let p = &self.panes[self.focus];
        let line = self.map_pane(self.focus, 1, p.cursor_line());
        m.conflicts.iter().position(|k| k.lines.contains(&line) || (k.lines.is_empty() && k.lines.start == line))
    }

    /// Go to the next / previous unresolved conflict
    pub fn conflict_nav(&mut self, next: bool) -> Option<String> {
        let m = self.merge.as_ref()?;
        if m.conflicts.iter().all(|k| k.resolved) {
            return Some(if m.conflicts.is_empty() { tr("沒有衝突").into() } else { tr("所有衝突都已解決").into() });
        }
        let p = &self.panes[self.focus];
        let line = self.map_pane(self.focus, 1, p.cursor_line());
        let at_start = p.doc.cursor == 0;
        let open = m.conflicts.iter().enumerate().filter(|(_, k)| !k.resolved);
        let target = if next {
            open.map(|(i, k)| (i, k.lines.start)).find(|&(_, l)| l > line || (at_start && l == 0))
        } else {
            open.map(|(i, k)| (i, k.lines.start)).filter(|&(_, l)| l < line).last()
        };
        let Some((i, _)) = target else {
            return Some(if next { tr("後面沒有未解決的衝突").into() } else { tr("前面沒有未解決的衝突").into() });
        };
        self.select_conflict(i);
        None
    }

    fn select_conflict(&mut self, i: usize) {
        let Some(m) = &self.merge else { return };
        let line = m.conflicts[i].lines.start;
        let pane = &mut self.panes[1];
        let off = pane.line_off(line);
        pane.doc.set_cursor(off, false);
        pane.doc.want_col = None;
        pane.scroll_to(line.saturating_sub(pane.view.rows as u64 / 3));
        pane.view.col_off = 0;
        self.cur = None;
        self.focus = 1;
        for (s, p) in self.panes.iter_mut().enumerate() {
            p.view.focus = s == 1;
        }
        self.align_to(1);
    }

    /// Replace the conflict at the cursor with theirs / mine / both, as one undo step
    pub fn resolve(&mut self, pick: Pick) -> String {
        let Some(m) = &self.merge else { return String::new() };
        let Some(i) = self.conflict_at_cursor() else {
            return tr("游標不在衝突上，請先用「下一個衝突」選一個衝突").into();
        };
        let k = &m.conflicts[i];
        let read = |s: usize, r: &Range<u64>| {
            let p = &self.panes[s];
            p.doc.buf.read(p.line_off(r.start), p.line_off(r.end))
        };
        let (t, mi) = (read(0, &k.theirs), read(2, &k.mine));
        let parts = match pick {
            Pick::Theirs => vec![t],
            Pick::Mine => vec![mi],
            Pick::TheirsMine => vec![t, mi],
            Pick::MineTheirs => vec![mi, t],
        };
        let mut bytes: Vec<u8> = Vec::new();
        for part in parts {
            if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                bytes.extend_from_slice(self.panes[1].doc.newline);
            }
            bytes.extend(part);
        }
        let old = k.lines.clone();
        let (a, b, bytes) = fit_chunk(bytes, self.panes[0].doc.newline, &self.panes[1], old.clone());
        let d = &mut self.panes[1].doc;
        d.buf.checkpoint(d.cursor);
        d.buf.delete(a, b);
        d.buf.insert(a, &bytes);
        d.anchor = None;
        d.cursor = a.min(d.buf.len());
        d.want_col = None;
        d.break_undo_group();
        // Place the conflict on the new lines; later conflicts shift
        let n = bytes.iter().filter(|&&c| c == b'\n').count() as u64 + u64::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
        let text = self.panes[1].text();
        let m = self.merge.as_mut().unwrap();
        m.conflicts[i].lines = old.start..old.start + n;
        for k in &mut m.conflicts[i + 1..] {
            k.lines = k.lines.start + n - (old.end - old.start)..k.lines.end + n - (old.end - old.start);
        }
        m.b_text = text;
        self.rediff();
        let how = match pick {
            Pick::Theirs => tr("左邊"),
            Pick::Mine => tr("右邊"),
            Pick::TheirsMine => tr("左邊＋右邊"),
            Pick::MineTheirs => tr("右邊＋左邊"),
        };
        trf!("已用{how}的內容解決衝突（Ctrl+Z 復原）", how = how)
    }

    /// Compare mode without files (2 or 3 panes); each pane is opened separately
    pub fn empty(n: usize, opts: Options, match_case: bool) -> Self {
        Self::with_panes((0..n.clamp(2, 3)).map(|_| Pane::empty()).collect(), opts, match_case)
    }

    fn with_panes(mut panes: Vec<Pane>, opts: Options, match_case: bool) -> Self {
        for p in &mut panes {
            p.doc.match_case = match_case;
        }
        let n = panes.len();
        let mut c = Compare {
            panes,
            pairs: Vec::new(),
            opts,
            versions: Vec::new(),
            focus: 0,
            bin_request: None,
            cur: None,
            cur_cursors: Vec::new(),
            widths: norm_widths(&[], n),
            merge: None,
            syntax_on: true,
        };
        c.assign_syntax();
        c.rediff();
        c.panes[0].view.focus = true;
        c
    }

    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    pub fn widths(&self) -> &[f32] {
        &self.widths
    }

    pub fn set_widths(&mut self, w: &[f32]) {
        self.widths = norm_widths(w, self.panes.len());
    }

    /// "左邊" / "中間" / "右邊"
    pub fn side_name(&self, s: usize) -> &'static str {
        side_name(s, self.panes.len())
    }

    /// Pane all scrolling and navigation is based on: B with three panes, else the left pane
    fn base(&self) -> usize {
        if self.panes.len() == 3 { 1 } else { 0 }
    }

    /// Open a file in pane s
    pub fn set_file(&mut self, s: usize, path: &Path) -> Result<(), String> {
        if self.is_merge() {
            return Err(tr("合併模式不能更換檔案").into());
        }
        if file::is_binary(path) {
            self.bin_request = Some((s, path.to_path_buf()));
            return Ok(());
        }
        let mut p = Pane::load(path, None)?;
        p.doc.match_case = self.panes[s].doc.match_case;
        p.doc.last_search = std::mem::take(&mut self.panes[s].doc.last_search);
        p.view.focus = self.panes[s].view.focus;
        self.panes[s] = p;
        self.assign_syntax();
        self.rediff();
        self.align_to(self.anchor_for(s));
        Ok(())
    }

    /// Close the file in pane s, leaving the pane empty (asks to save changes)
    pub fn clear(&mut self, s: usize) {
        if self.is_merge() || !self.panes[s].active() || !self.confirm_discard(&[s]) {
            return;
        }
        let mut p = Pane::empty();
        p.doc.match_case = self.panes[s].doc.match_case;
        p.doc.last_search = std::mem::take(&mut self.panes[s].doc.last_search);
        p.view.focus = self.panes[s].view.focus;
        self.panes[s] = p;
        self.assign_syntax();
        self.rediff();
    }

    /// Screen rect of pane s (header and body, last drawn frame)
    pub fn pane_rect(&self, s: usize) -> Rect {
        let r = self.panes[s].view.rect;
        Rect::from_min_max(pos2(r.left(), r.top() - HEADER_H), r.right_bottom())
    }

    /// Switch between two and three panes. A third pane is added empty on the right;
    /// going back to two asks to save the right pane. Returns false if cancelled
    pub fn set_three(&mut self, three: bool) -> bool {
        if self.is_merge() {
            return false;
        }
        match (three, self.panes.len()) {
            (true, 2) => {
                let mut p = Pane::empty();
                p.doc.match_case = self.panes[0].doc.match_case;
                self.panes.push(p);
            }
            (false, 3) => {
                if !self.confirm_discard(&[2]) {
                    return false;
                }
                self.panes.pop();
                self.focus = self.focus.min(1);
            }
            _ => return true,
        }
        let n = self.panes.len();
        self.widths = norm_widths(&[], n);
        self.rediff();
        for (s, p) in self.panes.iter_mut().enumerate() {
            p.view.focus = s == self.focus;
        }
        true
    }

    pub fn focus_side(&self) -> usize {
        self.focus
    }

    /// Pane has a file or text (drop targets prefer the others)
    pub fn is_open(&self, s: usize) -> bool {
        self.panes[s].active()
    }

    /// Pane under a screen position (last drawn frame)
    pub fn side_at(&self, pos: Pos2) -> Option<usize> {
        (0..self.panes.len()).find(|&s| self.panes[s].view.rect.x_range().contains(pos.x))
    }

    fn any_pair_open(&self) -> bool {
        self.pairs.iter().any(|p| p.open)
    }

    /// Recompute the diffs and per-line marks
    fn rediff(&mut self) {
        let n = self.panes.len();
        let texts: Vec<String> = self.panes.iter().map(Pane::text).collect();
        self.versions = self.panes.iter().map(|p| p.doc.buf.version()).collect();
        self.cur = None;
        self.update_conflicts(&texts);
        for (s, p) in self.panes.iter_mut().enumerate() {
            if let Some(sy) = p.syn.as_mut() {
                sy.set_text(&texts[s]);
            }
            let count = diff::lines(&texts[s]).len();
            p.marks = [
                if s > 0 { vec![Mark::Same; count] } else { Vec::new() },
                if s + 1 < n { vec![Mark::Same; count] } else { Vec::new() },
            ];
            p.spans.clear();
            p.gaps.clear();
        }
        self.pairs.clear();
        for k in 0..n - 1 {
            let t = Instant::now();
            let open = self.panes[k].active() && self.panes[k + 1].active();
            let mut pair = Pair { open, ..Pair::default() };
            if open {
                pair.diff = diff::diff(&texts[k], &texts[k + 1], &self.opts);
            }
            pair.ms = t.elapsed().as_secs_f64() * 1000.0;
            let (a, b) = self.panes.split_at_mut(k + 1);
            let (l, r) = (&mut a[k], &mut b[0]);
            let mut row = 0;
            for h in &pair.diff.hunks {
                pair.merged.push(row);
                row += h.left.len().max(h.right.len()) as u64;
                match h.kind {
                    Kind::Equal => {}
                    Kind::Insert => {
                        r.marks[0][h.right.clone()].fill(Mark::Only);
                        l.gaps.insert(h.left.start as u64, Kind::Insert);
                    }
                    Kind::Delete => {
                        l.marks[1][h.left.clone()].fill(Mark::Only);
                        r.gaps.insert(h.right.start as u64, Kind::Delete);
                    }
                    Kind::Change => {
                        l.marks[1][h.left.clone()].fill(Mark::Changed);
                        r.marks[0][h.right.clone()].fill(Mark::Changed);
                        for p in &h.pairs {
                            l.spans.entry(p.left as u64).or_default().extend(p.left_spans.iter().cloned());
                            r.spans.entry(p.right as u64).or_default().extend(p.right_spans.iter().cloned());
                        }
                    }
                }
            }
            pair.merged_total = row;
            self.pairs.push(pair);
        }
        // Overscroll only when the line counts differ and the last lines differ (surrounding whitespace ignored)
        let lines: Vec<Vec<&str>> = texts.iter().map(|t| diff::lines(t)).collect();
        let overscroll = self.pairs.iter().enumerate().any(|(k, pair)| {
            let (l, r) = (&lines[k], &lines[k + 1]);
            pair.open && l.len() != r.len() && l.last().map(|s| s.trim()) != r.last().map(|s| s.trim())
        });
        for p in &mut self.panes {
            p.overscroll = overscroll;
        }
    }

    /// Merge mode: move conflicts with the edits of B since the last call, recheck which are resolved
    fn update_conflicts(&mut self, texts: &[String]) {
        for p in &mut self.panes {
            p.hot.clear();
        }
        let Some(m) = self.merge.as_mut() else { return };
        let bt = &texts[1];
        if *bt != m.b_text {
            let d = diff::diff(&m.b_text, bt, &Options::default());
            for k in &mut m.conflicts {
                let r = merge::map_range(&d, &(k.lines.start as usize..k.lines.end as usize));
                k.lines = urange(&r);
            }
            m.b_text = bt.clone();
        }
        let lines = diff::lines(bt);
        for k in &mut m.conflicts {
            let (a, b) = (k.lines.start as usize, k.lines.end as usize);
            let cur: String = lines[a.min(lines.len())..b.min(lines.len())].concat();
            k.resolved = cur != k.base;
            if !k.resolved {
                self.panes[0].hot.push(k.theirs.clone());
                self.panes[1].hot.push(k.lines.clone());
                self.panes[2].hot.push(k.mine.clone());
            }
        }
    }

    pub fn set_options(&mut self, o: Options) {
        if o != self.opts {
            self.opts = o;
            self.rediff();
        }
    }

    /// Re-read one pane with another encoding
    fn reload(&mut self, s: usize, enc: Enc) -> Result<(), String> {
        let path = self.panes[s].doc.path.clone();
        let mut p = Pane::load(&path, Some(enc))?;
        p.doc.match_case = self.panes[s].doc.match_case;
        p.doc.last_search = std::mem::take(&mut self.panes[s].doc.last_search);
        p.doc.read_only |= self.panes[s].doc.read_only;
        p.title = self.panes[s].title.take();
        p.syn = self.panes[s].syn.take();
        self.panes[s] = p;
        self.rediff();
        self.align_to(self.anchor_for(s));
        Ok(())
    }

    /// Re-read all files from disk (same encodings), keeping the scroll position
    pub fn reload_all(&mut self) -> Result<(), String> {
        if self.is_merge() {
            return Err(tr("合併模式不能重新載入（會失去合併結果）").into());
        }
        let base = self.base();
        let line = self.panes[base].top_line();
        for s in 0..self.panes.len() {
            if self.panes[s].opened {
                let enc = self.panes[s].enc;
                self.reload(s, enc)?;
            }
        }
        self.panes[base].scroll_to(line);
        self.align_to(base);
        Ok(())
    }

    /// Swap the outer panes
    pub fn swap(&mut self) {
        if self.is_merge() {
            return;
        }
        let last = self.panes.len() - 1;
        self.panes.swap(0, last);
        self.widths.swap(0, last);
        if self.focus == 0 || self.focus == last {
            self.focus = last - self.focus;
        }
        self.rediff();
        self.align_to(self.base());
    }

    /// Hunk of pair p at the cursor of pane s (s must be in the pair)
    fn hunk_at_cursor(&self, p: usize, s: usize) -> Option<usize> {
        let line = self.panes[s].cursor_line();
        let k = s - p;
        let hs = &self.pairs[p].diff.hunks;
        (0..hs.len()).find(|&i| {
            let r = side(&hs[i], k);
            hs[i].kind != Kind::Equal && (r.contains(&line) || (r.is_empty() && r.start == line))
        })
    }

    /// Copy differences of pair p from side `from` (0 = left, 1 = right) to the other side as one undo step:
    /// `which` None = all, Some(i) = hunk i. Returns a status message
    fn copy(&mut self, p: usize, from: usize, which: Option<usize>) -> String {
        let (src, dst) = (p + from, p + 1 - from);
        if !self.pairs[p].open {
            return tr("請先開啟要比對的兩個檔案").into();
        }
        if self.panes[dst].doc.read_only {
            return trf!("「{v1}」是唯讀，無法修改", v1 = self.panes[dst].doc.name);
        }
        let hs = &self.pairs[p].diff.hunks;
        let list: Vec<usize> = match which {
            Some(i) => vec![i],
            None => (0..hs.len()).filter(|&i| hs[i].kind != Kind::Equal).collect(),
        };
        if list.is_empty() {
            return tr("沒有差異").into();
        }
        let edits: Vec<(u64, u64, Vec<u8>)> = list
            .iter()
            .map(|&i| merge_chunk(&self.panes[src], side(&hs[i], from), &self.panes[dst], side(&hs[i], 1 - from)))
            .collect();
        let d = &mut self.panes[dst].doc;
        d.buf.checkpoint(d.cursor);
        // Back to front so earlier offsets stay valid
        for (a, b, bytes) in edits.iter().rev() {
            d.buf.delete(*a, *b);
            d.buf.insert(*a, bytes);
        }
        d.anchor = None;
        d.cursor = edits[0].0.min(d.buf.len());
        d.want_col = None;
        d.break_undo_group();
        // Undo goes to the changed pane
        self.focus = dst;
        for (s, pane) in self.panes.iter_mut().enumerate() {
            pane.view.focus = s == dst;
        }
        let what = if which.is_some() { tr("這段差異").to_string() } else { trf!("全部 {v1} 處差異", v1 = list.len()) };
        trf!("已把{what}複製到{v2}（Ctrl+Z 復原）", what = what, v2 = self.side_name(dst))
    }

    /// Merge arrows / toolbar: copy to the right (or left) neighbour. Uses the current difference,
    /// else the focused pane and its cursor; `all` copies every difference of that pair
    pub fn copy_dir(&mut self, to_right: bool, all: bool) -> String {
        let from = if to_right { 0 } else { 1 };
        if let Some((p, i)) = self.current() {
            return self.copy(p, from, (!all).then_some(i));
        }
        let f = self.focus;
        let p = match (to_right, f) {
            (true, f) if f + 1 < self.panes.len() => f,
            (false, f) if f > 0 => f - 1,
            _ => return trf!("{v1}的欄沒有{v2}邊的欄", v1 = self.side_name(f), v2 = if to_right { tr("右") } else { tr("左") }),
        };
        if all {
            return self.copy(p, from, None);
        }
        match self.hunk_at_cursor(p, f) {
            Some(i) => self.copy(p, from, Some(i)),
            None => tr("游標不在差異上，請先選一個差異（F7 / 點連接帶）").into(),
        }
    }

    pub fn any_dirty(&self) -> bool {
        self.panes.iter().any(Pane::dirty)
    }

    pub fn toggle_read_only(&mut self, s: usize) {
        let p = &mut self.panes[s];
        if p.opened {
            p.doc.read_only = !p.doc.read_only;
        }
    }

    /// Save pane s (save_as: ask for a path). Ok(None) = cancelled by the user
    pub fn save(&mut self, s: usize, mut save_as: bool) -> Result<Option<String>, String> {
        let result = self.is_merge() && s == 1;
        if result {
            // The merge result always goes to the output file
            save_as = false;
            let (n, done) = self.conflict_counts();
            if done < n && !ask(rfd::MessageLevel::Warning, &trf!("還有 {v1} 個衝突未解決，仍要儲存合併結果嗎？", v1 = n - done)) {
                return Ok(None);
            }
        }
        let p = &self.panes[s];
        if !p.active() {
            return Err(tr("這一欄沒有內容").into());
        }
        // Untitled text: always ask for a path
        let save_as = save_as || !p.opened;
        let path = if save_as {
            let name = if p.opened { p.doc.name.as_str() } else { tr("未命名.txt") };
            let mut dlg = rfd::FileDialog::new().set_title(tr("另存新檔")).set_file_name(name);
            if let Some(dir) = p.doc.path.parent() {
                dlg = dlg.set_directory(dir);
            }
            match dlg.save_file() {
                Some(x) => x,
                None => return Ok(None),
            }
        } else {
            p.doc.path.clone()
        };
        if p.had_errors && !ask(
            rfd::MessageLevel::Warning,
            &trf!("「{name}」讀取時有無法解碼的位元組（已換成 �），存檔後原本的位元組會遺失。\n\n仍要儲存嗎？", name = p.doc.name),
        ) {
            return Ok(None);
        }
        let mut enc = p.enc;
        let text = p.doc.buf.snapshot();
        let bytes = match file::encode(&text, enc) {
            Ok(b) => b,
            Err(u) => {
                let chars: String = u.chars.iter().collect();
                let q = trf!(
                    "有 {n} 個字元無法以 {enc} 表示：{chars}\n\n要改用 UTF-8 儲存嗎？（選「否」取消儲存）",
                    n = u.count,
                    enc = enc.name(),
                    chars = chars
                );
                if !ask(rfd::MessageLevel::Warning, &q) {
                    return Ok(None);
                }
                enc = Enc::UTF8;
                file::encode(&text, enc).map_err(|_| tr("儲存失敗：無法編碼").to_string())?
            }
        };
        std::fs::write(&path, &bytes).map_err(|e| trf!("儲存失敗：{v1}：{e}", v1 = path.display(), e = e))?;
        let p = &mut self.panes[s];
        p.doc.buf.mark_saved();
        p.doc.name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        p.doc.path = path;
        p.enc = enc;
        p.had_errors = false;
        p.missing = false;
        p.unsaved = false;
        let named = !std::mem::replace(&mut p.opened, true);
        if named {
            self.assign_syntax();
            self.rediff();
        }
        if result {
            if let Some(m) = self.merge.as_mut() {
                m.saved = true;
            }
        }
        let p = &self.panes[s];
        Ok(Some(trf!("已儲存「{name}」（{v2}）", name = p.doc.name, v2 = enc.name())))
    }

    /// Ask to save each modified pane in `sides`; false = the user cancelled (or saving failed)
    pub fn confirm_discard(&mut self, sides: &[usize]) -> bool {
        for &s in sides {
            if !self.panes.get(s).is_some_and(Pane::dirty) {
                continue;
            }
            let r = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("BigEdit")
                .set_description(trf!("「{v1}」有未儲存的修改，要先儲存嗎？", v1 = self.panes[s].label()))
                .set_buttons(rfd::MessageButtons::YesNoCancel)
                .show();
            match r {
                rfd::MessageDialogResult::Yes => match self.save(s, false) {
                    Ok(Some(_)) => {}
                    Ok(None) => return false,
                    Err(e) => {
                        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("BigEdit").set_description(e).show();
                        return false;
                    }
                },
                rfd::MessageDialogResult::No => {}
                _ => return false,
            }
        }
        true
    }

    pub fn confirm_discard_all(&mut self) -> bool {
        let all: Vec<usize> = (0..self.panes.len()).collect();
        self.confirm_discard(&all)
    }

    /// Focused pane (search, goto)
    pub fn focused(&mut self) -> (&mut Doc, &mut TextView) {
        let p = &mut self.panes[self.focus];
        (&mut p.doc, &mut p.view)
    }

    pub fn focused_doc(&self) -> &Doc {
        &self.panes[self.focus].doc
    }

    /// Map a line of pane `src` to pane `dst` through the pairs in between
    fn map_pane(&self, src: usize, dst: usize, line: u64) -> u64 {
        let (mut s, mut l) = (src, line);
        while s != dst {
            if dst > s {
                l = self.pairs[s].map(0, l);
                s += 1;
            } else {
                l = self.pairs[s - 1].map(1, l);
                s -= 1;
            }
        }
        l
    }

    /// Pane to align pane s with: the base, or for the base itself its neighbour
    fn anchor_for(&self, s: usize) -> usize {
        match (s == self.base(), self.panes.len()) {
            (false, _) => self.base(),
            (true, 2) => 1 - s,
            _ => s,
        }
    }

    /// Scroll every other pane to match pane `src`
    fn align_to(&mut self, src: usize) {
        let p = &self.panes[src];
        let top = p.top_line();
        let rows = (p.view.rows as u64).max(1);
        let below = p.doc.buf.line_count().unwrap_or(0).saturating_sub(top + rows);
        // Anchor row on screen: the middle; near the start / end of the file it moves to the top / bottom edge
        let a = if top < rows / 2 {
            top
        } else if below < rows / 2 {
            rows - below
        } else {
            rows / 2
        };
        let anchor = top + a;
        for o in 0..self.panes.len() {
            if o != src {
                let m = self.map_pane(src, o, anchor);
                self.panes[o].scroll_to(m.saturating_sub(a));
            }
        }
        self.panes[src].last_top = self.panes[src].view.top;
    }

    /// File on disk shown in pane s
    pub fn pane_file(&self, s: usize) -> Option<PathBuf> {
        self.panes.get(s).filter(|p| p.opened && !p.missing).map(|p| p.doc.path.clone())
    }

    /// Paths and titles when exactly two files on disk are compared (switch to binary compare)
    pub fn file_pair(&self) -> Option<(Vec<PathBuf>, Vec<Option<String>>)> {
        if self.panes.len() != 2 || self.is_merge() || self.panes.iter().any(|p| !p.opened || p.missing) {
            return None;
        }
        Some((self.panes.iter().map(|p| p.doc.path.clone()).collect(), self.panes.iter().map(|p| p.title.clone()).collect()))
    }

    pub fn title(&self) -> String {
        if !self.panes.iter().any(|p| p.opened) {
            return tr("比對模式").into();
        }
        self.panes.iter().map(Pane::label).collect::<Vec<_>>().join(" ↔ ")
    }

    /// Sort key of a difference: its start line in the base pane, then the pair
    fn key(&self, (p, i): DiffRef) -> (u64, usize) {
        let s = self.base() - p; // side of the base pane within pair p (0 or 1)
        (side(&self.pairs[p].diff.hunks[i], s.min(1)).start, p)
    }

    /// All differences ordered by position in the base pane
    fn changes(&self) -> Vec<DiffRef> {
        let mut v: Vec<DiffRef> = Vec::new();
        for (p, pair) in self.pairs.iter().enumerate() {
            v.extend((0..pair.diff.hunks.len()).filter(|&i| pair.diff.hunks[i].kind != Kind::Equal).map(|i| (p, i)));
        }
        v.sort_by_key(|&d| self.key(d));
        v
    }

    fn cursors(&self) -> Vec<u64> {
        self.panes.iter().map(|p| p.doc.cursor).collect()
    }

    /// Current difference if the cursors have not moved since it was selected
    fn current(&self) -> Option<DiffRef> {
        self.cur.filter(|_| self.cur_cursors == self.cursors())
    }

    /// "差異 3 / 12" or "差異 12 處"
    pub fn position_text(&self) -> String {
        if !self.any_pair_open() {
            return tr("請貼上文字或開啟檔案").into();
        }
        let ch = self.changes();
        if ch.is_empty() {
            return tr("內容相同").into();
        }
        match self.current().and_then(|c| ch.iter().position(|&d| d == c)) {
            Some(k) => trf!("差異 {v1} / {v2}", v1 = k + 1, v2 = ch.len()),
            None => trf!("差異 {v1} 處", v1 = ch.len()),
        }
    }

    pub fn status(&self) -> String {
        if !self.any_pair_open() {
            return self.position_text();
        }
        let mut s = self.position_text();
        if self.panes.len() == 3 {
            let part = |p: &Pair| if p.open { trf!("{v1} 處", v1 = p.changes()) } else { tr("未開啟").into() };
            s.push_str(&trf!("（左↔中 {v1}、中↔右 {v2}）", v1 = part(&self.pairs[0]), v2 = part(&self.pairs[1])));
        }
        let ms: f64 = self.pairs.iter().map(|p| p.ms).sum();
        s.push_str(&trf!("   比對 {ms} ms", ms = format!("{:.1}", ms)));
        if self.pairs.iter().any(|p| p.diff.timed_out) {
            s.push_str(tr("   （比對逾時，結果可能不是最精簡）"));
        }
        s
    }

    /// Go to a difference; returns a message when there is nowhere to go
    pub fn nav(&mut self, n: Nav) -> Option<String> {
        let ch = self.changes();
        let (first, last) = (*ch.first()?, *ch.last()?);
        let target = match (n, self.current()) {
            (Nav::First, _) => Some(first),
            (Nav::Last, _) => Some(last),
            (Nav::Next, Some(c)) => ch.iter().skip_while(|&&d| d != c).nth(1).copied(),
            (Nav::Prev, Some(c)) => ch.iter().rev().skip_while(|&&d| d != c).nth(1).copied(),
            (dir, None) => {
                // From the cursor of the focused pane, in base-pane lines
                let p = &self.panes[self.focus];
                let line = self.map_pane(self.focus, self.base(), p.cursor_line());
                let at_start = p.doc.cursor == 0;
                if dir == Nav::Next {
                    ch.iter().copied().find(|&d| {
                        let k = self.key(d).0;
                        k > line || (at_start && k == 0)
                    })
                } else {
                    ch.iter().rev().copied().find(|&d| self.key(d).0 < line)
                }
            }
        };
        match target {
            Some(d) => {
                self.select(d, true);
                None
            }
            None if n == Nav::Next => Some(tr("已經是最後一個差異").into()),
            None => Some(tr("已經是第一個差異").into()),
        }
    }

    /// Make a difference current: cursors at its start, optionally scrolled about a third from the top
    fn select(&mut self, (p, i): DiffRef, scroll: bool) {
        let h = self.pairs[p].diff.hunks[i].clone();
        for k in 0..2 {
            let line = side(&h, k).start;
            let pane = &mut self.panes[p + k];
            let off = pane.line_off(line);
            pane.doc.set_cursor(off, false);
            pane.doc.want_col = None;
            if scroll {
                let target = line.saturating_sub(pane.view.rows as u64 / 3);
                pane.scroll_to(target);
                pane.view.col_off = 0;
            }
            pane.last_top = pane.view.top;
            pane.last_col = pane.view.col_off;
        }
        // The pane outside the pair follows the base pane
        if scroll && self.panes.len() == 3 {
            let other = if p == 0 { 2 } else { 0 };
            let m = self.map_pane(1, other, self.panes[1].top_line());
            self.panes[other].scroll_to(m);
        }
        self.cur = Some((p, i));
        self.cur_cursors = self.cursors();
    }

    /// Draw the compare view; `needle` highlights search matches in the focused pane. Returns a status message if any
    pub fn show(&mut self, ui: &mut egui::Ui, font_size: f32, line_numbers: bool, needle: Option<&Pattern>) -> Option<String> {
        if self.versions != self.panes.iter().map(|p| p.doc.buf.version()).collect::<Vec<_>>() {
            self.rediff();
        }
        let n = self.panes.len();
        let mut msg = None;
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let c = colors(ui.visuals().dark_mode);
        let bar = Rect::from_min_max(pos2(full.right() - BAR_W, full.top()), full.right_bottom());
        let space = (full.width() - BAR_W - GUTTER_W * (n - 1) as f32).max(50.0 * n as f32);
        let ws: Vec<f32> = self.widths.iter().map(|w| (w * space).max(50.0)).collect();
        let mut xs = vec![full.left()];
        for s in 1..n {
            xs.push(xs[s - 1] + ws[s - 1] + GUTTER_W);
        }
        let prev_focus = self.focus;
        let cur = self.current();
        // Merge mode: the conflict at the cursor is framed in all three panes
        let cframe = self.conflict_at_cursor().map(|i| {
            let k = &self.merge.as_ref().unwrap().conflicts[i];
            let col = if k.resolved { c.current } else { c.conflict_mark };
            ([k.theirs.clone(), k.lines.clone(), k.mine.clone()], col)
        });

        for s in 0..n {
            let x = xs[s];
            let head = Rect::from_min_size(pos2(x, full.top()), vec2(ws[s], HEADER_H));
            let body = Rect::from_min_max(pos2(x, head.bottom()), pos2(x + ws[s], full.bottom()));
            let mut act = None;
            ui.scope_builder(egui::UiBuilder::new().max_rect(head).id_salt(("cmp_head", s)), |ui| {
                act = self.header(ui, s);
            });
            let r = match act {
                Some(HeadAction::Enc(e)) if self.confirm_discard(&[s]) => self.reload(s, e),
                Some(HeadAction::Open) => self.open_dialog(s),
                Some(HeadAction::Save) => self.save(s, false).map(|m| msg = m),
                Some(HeadAction::ReadOnly) => {
                    self.toggle_read_only(s);
                    Ok(())
                }
                Some(HeadAction::Close) => {
                    self.clear(s);
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(m) = r {
                msg = Some(m);
            }
            let frame = match &cframe {
                Some((f, col)) => Some((f[s].clone(), *col)),
                None => cur.filter(|&(p, _)| s == p || s == p + 1).map(|(p, i)| (side(&self.pairs[p].diff.hunks[i], s - p), c.current)),
            };
            let focused = s == self.focus;
            let opened = self.panes[s].active();
            let syntax_on = self.syntax_on;
            let max_top = self.panes[s].max_top();
            let Pane { doc, view, marks, spans, gaps, hot, syn, .. } = &mut self.panes[s];
            // Highlight around the view of the last frame; unfinished lines follow in the next frames
            if let Some(sy) = syn.as_mut().filter(|_| syntax_on) {
                sy.set_dark(ui.visuals().dark_mode);
                let top = view.top_line(doc).unwrap_or(0);
                let rows = view.rows as u64;
                if !sy.prepare(top.saturating_sub(rows)..top + rows * 2, std::time::Duration::from_millis(8)) {
                    ui.ctx().request_repaint();
                }
            }
            let syn = syn.as_ref().filter(|_| syntax_on);
            let decor = PaneDecor { marks, spans, gaps, hot, syn, middle: n == 3 && s == 1, frame, c: &c };
            let opts = ViewOpts { font_size, needle: needle.filter(|_| focused), decor: Some(&decor), line_numbers, max_top: Some(max_top) };
            let out = ui
                .scope_builder(egui::UiBuilder::new().max_rect(body).id_salt(("cmp_body", s)), |ui| view.show(ui, doc, &opts))
                .inner;
            if out.focused || out.pointer {
                self.focus = s;
            }
            if out.msg.is_some() {
                msg = out.msg;
            }
            if !opened {
                ui.painter().text(
                    body.center(),
                    egui::Align2::CENTER_CENTER,
                    tr("直接貼上或輸入文字\n或按標題列的資料夾按鈕、把檔案拖放到這一欄"),
                    egui::FontId::proportional(15.0),
                    ui.visuals().weak_text_color(),
                );
            }
        }
        // Search settings follow the focus
        if self.focus != prev_focus {
            let (search, case) = (self.panes[prev_focus].doc.last_search.clone(), self.panes[prev_focus].doc.match_case);
            let d = &mut self.panes[self.focus].doc;
            d.last_search = search;
            d.match_case = case;
        }

        for k in 0..n - 1 {
            let (x0, x1) = (xs[k] + ws[k], xs[k + 1]);
            self.splitter(ui, k, Rect::from_min_max(pos2(x0, full.top()), pos2(x1, full.top() + HEADER_H)), space);
            let gutter = Rect::from_min_max(pos2(x0, full.top() + HEADER_H), pos2(x1, full.bottom()));
            if let Some(m) = self.bands(ui, k, gutter, &c) {
                msg = Some(m);
            }
        }
        self.sync_scroll(ui.ctx());
        self.overview(ui, bar, &c);
        msg
    }

    /// Handle above a gutter: drag to resize the panes on both sides, double-click for equal widths
    fn splitter(&mut self, ui: &mut egui::Ui, k: usize, r: Rect, space: f32) {
        let resp = ui.interact(r, ui.scope_id().with(("cmp_split", k)), Sense::click_and_drag());
        let p = ui.painter();
        p.rect_filled(r, 0.0, ui.visuals().panel_fill);
        p.rect_filled(r, 0.0, ui.visuals().faint_bg_color);
        let active = resp.hovered() || resp.dragged();
        let col = if active { ui.visuals().strong_text_color() } else { ui.visuals().weak_text_color() };
        for dx in [-3.0, 3.0] {
            let x = r.center().x + dx;
            p.line_segment([pos2(x, r.top() + 7.0), pos2(x, r.bottom() - 7.0)], Stroke::new(1.0, col));
        }
        let resp = resp.on_hover_text(tr("拖曳調整欄寬，按兩下恢復等寬"));
        if active {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if resp.double_clicked() {
            self.widths = norm_widths(&[], self.panes.len());
        } else if resp.dragged() {
            let d = resp.drag_delta().x / space;
            let (a, b) = (self.widths[k] + d, self.widths[k + 1] - d);
            if a >= MIN_WIDTH && b >= MIN_WIDTH {
                self.widths[k] = a;
                self.widths[k + 1] = b;
            }
        }
    }

    /// File dialog for pane s
    pub fn open_dialog(&mut self, s: usize) -> Result<(), String> {
        let title = trf!("開啟{v1}的檔案", v1 = self.side_name(s));
        let mut dlg = rfd::FileDialog::new().set_title(title);
        if let Some(dir) = self.panes.iter().filter(|p| p.opened).find_map(|p| p.doc.path.parent()) {
            dlg = dlg.set_directory(dir);
        }
        match dlg.pick_file() {
            Some(path) if self.confirm_discard(&[s]) => self.set_file(s, &path),
            _ => Ok(()),
        }
    }

    /// Pane header: open / save buttons, name, flags, encoding dropdown
    fn header(&mut self, ui: &mut egui::Ui, s: usize) -> Option<HeadAction> {
        let p = &self.panes[s];
        let name_of_side = self.side_name(s);
        let merging = self.is_merge();
        let mut chosen = None;
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().faint_bg_color);
        ui.horizontal_centered(|ui| {
            // Encoding dropdown first (right), then buttons and the name in the remaining space (name truncates)
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(4.0);
                if p.active() && !merging && super::widgets::close_button(ui).on_hover_text(trf!("關閉{name_of_side}的檔案", name_of_side = name_of_side)).clicked() {
                    chosen = Some(HeadAction::Close);
                }
                // Narrow panes drop the encoding dropdown, then the read-only toggle
                let wide = ui.available_width() > 300.0;
                if p.opened && wide {
                    egui::ComboBox::from_id_salt(("cmp_enc", s))
                        .selected_text(p.enc.name())
                        .width(96.0)
                        .show_ui(ui, |ui| {
                            for e in encoding::choices() {
                                if ui.selectable_label(e == p.enc, e.name()).clicked() && e != p.enc {
                                    chosen = Some(HeadAction::Enc(e));
                                }
                            }
                        })
                        .response
                        .on_hover_text(tr("以其他編碼重新讀取"));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add_space(2.0);
                    let tip = trf!("開啟{name_of_side}的檔案…", name_of_side = name_of_side);
                    if !merging && super::toolbar::tool_button(ui, super::icons::FOLDER_OPEN, &tip, true, false).clicked() {
                        chosen = Some(HeadAction::Open);
                    }
                    let save_tip = trf!("儲存{name_of_side}的檔案 (Ctrl+S)", name_of_side = name_of_side);
                    if super::toolbar::tool_button(ui, super::icons::FLOPPY_DISK, &save_tip, p.dirty() || (!p.opened && p.active()), false).clicked() {
                        chosen = Some(HeadAction::Save);
                    }
                    let show_ro = p.opened && ui.available_width() > 150.0;
                    let flags_w = if p.missing { 70.0 } else { 0.0 } + if p.had_errors { 20.0 } else { 0.0 };
                    let name_w = (ui.available_width() - flags_w - if show_ro { 44.0 } else { 0.0 }).max(16.0);
                    let mut name = p.label().to_string();
                    if p.dirty() {
                        name.push_str(" *");
                    }
                    let name = egui::RichText::new(name);
                    let name = if self.focus == s && p.active() { name.strong() } else if p.active() { name } else { name.weak() };
                    let path = p.doc.path.display().to_string();
                    ui.scope(|ui| {
                        ui.set_max_width(name_w);
                        let r = ui.add(egui::Label::new(name).truncate());
                        if p.opened {
                            r.on_hover_text(path);
                        }
                    });
                    if p.missing {
                        ui.colored_label(ui.visuals().warn_fg_color, tr("（不存在）")).on_hover_text(tr("檔案不存在，當作空白內容"));
                    }
                    if p.had_errors {
                        ui.colored_label(ui.visuals().warn_fg_color, "⚠")
                            .on_hover_text(tr("有無法解碼的位元組，已換成 �，存回時會改變檔案。\n可試著改用其他編碼。"));
                    }
                    if show_ro {
                        let tip = if p.doc.read_only { tr("唯讀：點一下改為可編輯") } else { tr("點一下設為唯讀") };
                        let ro = egui::RichText::new(tr("唯讀")).size(12.0);
                        let ro = if p.doc.read_only { ro.color(ui.visuals().warn_fg_color) } else { ro.weak() };
                        if ui.add(egui::Button::new(ro).frame_when_inactive(false)).on_hover_text(tip).clicked() {
                            chosen = Some(HeadAction::ReadOnly);
                        }
                    }
                });
            });
        });        chosen
    }

    /// Connecting bands of pair k; clicking a band makes it the current difference.
    /// Merge arrows copy a hunk to the other side. Returns a status message
    fn bands(&mut self, ui: &mut egui::Ui, k: usize, gutter: Rect, c: &Colors) -> Option<String> {
        let painter = ui.painter_at(gutter);
        let bg = if ui.visuals().dark_mode { Color32::from_rgb(0x26, 0x30, 0x3c) } else { Color32::from_rgb(0xdf, 0xe9, 0xf5) };
        painter.rect_filled(gutter, 0.0, bg);
        let cur = self.current();
        let click = ui
            .interact(gutter, ui.scope_id().with(("cmp_bands", k)), Sense::click())
            .clicked()
            .then(|| ui.ctx().input(|i| i.pointer.interact_pos()))
            .flatten();
        let mut clicked = None;
        let mut merge = None;
        // Layout: [arrows ->][lines][<- arrows]
        let (lp, rp) = (&self.panes[k], &self.panes[k + 1]);
        let writable = [!lp.doc.read_only, !rp.doc.read_only];
        let mut visible = Vec::new();
        let line_h = [lp.view.line_h, rp.view.line_h];
        let size = |s: usize| line_h[s].clamp(12.0, 16.0);
        // Arrow y on side s: the first line of the hunk; a hunk starting above the view keeps its arrow at the top edge.
        // An empty side uses its insertion marker
        let arrow_y = |s: usize, top: f32, bottom: f32| {
            if bottom <= top {
                return top;
            }
            let (lh, sz) = (line_h[s], size(s));
            (top + lh / 2.0).max((gutter.top() + sz / 2.0).min(bottom.max(top + lh) - sz / 2.0))
        };
        for (i, h) in self.pairs[k].diff.hunks.iter().enumerate() {
            if h.kind == Kind::Equal {
                continue;
            }
            let (l, r) = (side(h, 0), side(h, 1));
            let (Some(l0), Some(l1), Some(r0), Some(r1)) = (lp.line_y(l.start), lp.line_y(l.end), rp.line_y(r.start), rp.line_y(r.end))
            else {
                continue;
            };
            if l1.max(r1) < gutter.top() || l0.min(r0) > gutter.bottom() {
                continue;
            }
            let current = cur == Some((k, i));
            let stroke = if current { Stroke::new(2.0, c.current) } else { Stroke::new(1.0, c.mark(h.kind)) };
            // One line joining the two arrows; without an arrow the line reaches the pane edge
            // A side without an arrow joins at the hunk's top edge
            let ys = [if writable[1] { arrow_y(0, l0, l1) } else { l0 }, if writable[0] { arrow_y(1, r0, r1) } else { r0 }];
            let a = pos2(if writable[1] { gutter.left() + (ARROW_W + size(0)) / 2.0 } else { gutter.left() }, ys[0]);
            let b = pos2(if writable[0] { gutter.right() - (ARROW_W + size(1)) / 2.0 } else { gutter.right() }, ys[1]);
            painter.line_segment([a, b], stroke);
            visible.push((i, h.kind, ys));
            if let Some(p) = click.filter(|p| p.x >= a.x && p.x <= b.x) {
                let t = (p.x - a.x) / (b.x - a.x).max(1.0);
                if (p.y - (a.y + (b.y - a.y) * t)).abs() <= 4.0 {
                    clicked = Some(i);
                }
            }
        }
        // Arrows in their own columns, drawn after all lines
        for (i, kind, ys) in visible {
            for (from, x) in [(0, gutter.left() + ARROW_W / 2.0), (1, gutter.right() - ARROW_W / 2.0)] {
                if !writable[1 - from] {
                    continue;
                }
                let (y, size) = (ys[from], size(from));
                if y > gutter.bottom() - size / 2.0 {
                    continue;
                }
                let r = Rect::from_center_size(pos2(x, y), vec2(size, size));
                let resp = ui
                    .interact(r, ui.scope_id().with(("cmp_merge", k, i, from)), Sense::click())
                    .on_hover_text(if from == 0 { tr("複製到右邊") } else { tr("複製到左邊") });
                let bg = if resp.hovered() { c.mark(kind) } else { bg };
                let fg = if resp.hovered() { Color32::WHITE } else { c.mark(kind) };
                painter.rect(r, 3.0, bg, Stroke::new(1.0, c.mark(kind)), egui::StrokeKind::Inside);
                let icon = if from == 0 { super::icons::ARROW_FAT_RIGHT } else { super::icons::ARROW_FAT_LEFT };
                painter.text(r.center(), egui::Align2::CENTER_CENTER, icon, egui::FontId::proportional(size - 4.0), fg);
                if resp.clicked() {
                    merge = Some((i, from));
                }
            }
        }
        if let Some((i, from)) = merge {
            return Some(self.copy(k, from, Some(i)));
        }
        if let Some(i) = clicked {
            self.select((k, i), false);
        }
        None
    }

    /// Keep the other panes aligned with the one the user scrolled
    fn sync_scroll(&mut self, ctx: &egui::Context) {
        let n = self.panes.len();
        let moved: Vec<usize> = (0..n).filter(|&s| self.panes[s].view.top != self.panes[s].last_top).collect();
        // Prefer the focused pane when several moved
        let src = if moved.contains(&self.focus) { Some(self.focus) } else { moved.first().copied() };
        if let Some(s) = src {
            if let Some(top) = self.panes[s].view.top_line(&self.panes[s].doc) {
                // Scrolled past the end: hold at the last line in the middle
                if top > self.panes[s].max_top() {
                    self.panes[s].scroll_to(top);
                }
                self.align_to(s);
                ctx.request_repaint();
            }
        }
        if let Some(s) = (0..n).find(|&s| self.panes[s].view.col_off != self.panes[s].last_col) {
            let col = self.panes[s].view.col_off;
            for p in &mut self.panes {
                p.view.col_off = col;
            }
            ctx.request_repaint();
        }
        for p in &mut self.panes {
            p.last_top = p.view.top;
            p.last_col = p.view.col_off;
        }
    }

    /// Overview bar: differences in merged-row coordinates, the visible range, click to jump.
    /// With three panes the bar is split: left half = left↔middle, right half = middle↔right
    fn overview(&mut self, ui: &mut egui::Ui, bar: Rect, c: &Colors) {
        let painter = ui.painter_at(bar);
        painter.rect_filled(bar, 0.0, ui.visuals().extreme_bg_color);
        let n_pairs = self.pairs.len();
        let w = bar.width() / n_pairs as f32;
        let base = self.base();
        let mut jump = None;
        for (k, pair) in self.pairs.iter().enumerate() {
            let col = Rect::from_min_max(pos2(bar.left() + w * k as f32, bar.top()), pos2(bar.left() + w * (k + 1) as f32, bar.bottom()));
            let total = pair.merged_total.max(1) as f32;
            let y_of = |row: u64| col.top() + row as f32 / total * col.height();
            let inner = col.shrink2(vec2(if n_pairs == 1 { 3.0 } else { 1.5 }, 0.0));
            for (h, &start) in pair.diff.hunks.iter().zip(&pair.merged) {
                if h.kind == Kind::Equal {
                    continue;
                }
                let rows = h.left.len().max(h.right.len()) as u64;
                let (y0, y1) = (y_of(start), y_of(start + rows));
                let r = Rect::from_min_max(pos2(inner.left(), y0), pos2(inner.right(), y1.max(y0 + 2.0)));
                painter.rect_filled(r, 0.0, c.mark(h.kind));
            }
            // Visible range of the base pane
            if pair.open {
                let s = base - k; // side of the base pane within this pair
                let p = &self.panes[base];
                let row = pair.merged_row(s.min(1), p.top_line());
                let r = Rect::from_min_max(pos2(col.left() + 1.0, y_of(row)), pos2(col.right() - 1.0, y_of(row + p.view.rows as u64)));
                painter.rect_stroke(r, 2.0, Stroke::new(1.0, ui.visuals().text_color()), egui::StrokeKind::Inside);
            }
            let resp = ui.interact(col, ui.scope_id().with(("cmp_overview", k)), Sense::click_and_drag());
            if resp.is_pointer_button_down_on() {
                if let Some(pos) = resp.interact_pointer_pos() {
                    jump = Some((k, (((pos.y - col.top()) / col.height()).clamp(0.0, 1.0) * total) as u64));
                }
            }
        }
        if let Some((k, row)) = jump {
            self.jump_to_row(k, row);
        }
    }

    /// Scroll the panes of pair k so the merged row sits about a third from the top; the others follow
    fn jump_to_row(&mut self, k: usize, row: u64) {
        let pair = &self.pairs[k];
        let i = pair.merged.partition_point(|&r| r <= row).saturating_sub(1);
        let Some(h) = pair.diff.hunks.get(i).cloned() else { return };
        let off = row - pair.merged[i];
        for s in 0..2 {
            let r = side(&h, s);
            let line = r.start + off.min((r.end - r.start).saturating_sub(1));
            let p = &mut self.panes[k + s];
            let target = line.saturating_sub(p.view.rows as u64 / 3);
            p.scroll_to(target);
        }
        if self.panes.len() == 3 {
            self.align_to(1);
        }
    }
}

/// "左邊" / "中間" / "右邊" for pane s of n
pub(crate) fn side_name(s: usize, n: usize) -> &'static str {
    match (s, n) {
        (0, _) => tr("左邊"),
        (1, 3) => tr("中間"),
        _ => tr("右邊"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("bigedit_cmpview_{}_{tag}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn open_n(tag: &str, texts: &[&str]) -> Compare {
        let d = dir(tag);
        let paths: Vec<std::path::PathBuf> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let p = d.join(format!("{}.txt", (b'a' + i as u8) as char));
                std::fs::write(&p, t).unwrap();
                p
            })
            .collect();
        let refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        Compare::open(&refs, Options { ignore_eol: true, ..Options::default() }, false).unwrap()
    }

    fn open(tag: &str, a: &str, b: &str) -> Compare {
        open_n(tag, &[a, b])
    }

    fn content(c: &Compare, s: usize) -> String {
        c.panes[s].text()
    }

    #[test]
    fn line_mapping_and_marks() {
        // a: x 1 2 3 y     b: x 9 9 9 9 y z
        let c = open("map", "x\n1\n2\n3\ny\n", "x\n9\n9\n9\n9\ny\nz\n");
        let p = &c.pairs[0];
        assert_eq!(p.map(0, 0), 0);
        assert_eq!(p.map(0, 4), 5);
        assert_eq!(p.map(1, 5), 4);
        // Inside a changed hunk: proportional
        assert_eq!(p.map(1, 3), 2);
        // Past the end
        assert_eq!(p.map(0, 5), 7);
        assert!(c.panes[0].marks[1][1..4].iter().all(|m| *m == Mark::Changed));
        assert_eq!(c.panes[1].marks[0][6], Mark::Only);
        assert_eq!(c.panes[0].gaps.get(&5), Some(&Kind::Insert));
        // Merged rows: x | 4 rows | y | z
        assert_eq!(p.merged_total, 7);
        assert_eq!(p.merged_row(0, 4), 5);
    }

    #[test]
    fn line_endings_ignored_by_option() {
        let mut c = open("eol", "a\r\nb\r\n", "a\nb\n");
        assert_eq!(c.pairs[0].diff.change_count(), 0);
        c.set_options(Options::default());
        assert_eq!(c.pairs[0].diff.change_count(), 1);
    }

    #[test]
    fn navigation() {
        // Changes at lines 1, 3 and an insert at the end
        let mut c = open("nav", "a\nb\nc\nd\ne\n", "a\nB\nc\nD\ne\nf\n");
        assert_eq!(c.changes().len(), 3);
        // From the start: first difference, then the next ones
        assert_eq!(c.nav(Nav::Next), None);
        assert_eq!(c.position_text(), "差異 1 / 3");
        assert_eq!(c.panes[0].cursor_line(), 1);
        c.nav(Nav::Next);
        assert_eq!(c.panes[1].cursor_line(), 3);
        c.nav(Nav::Next);
        assert_eq!(c.position_text(), "差異 3 / 3");
        assert!(c.nav(Nav::Next).is_some(), "past the last difference");
        c.nav(Nav::First);
        assert_eq!(c.position_text(), "差異 1 / 3");
        assert!(c.nav(Nav::Prev).is_some(), "before the first difference");
        c.nav(Nav::Last);
        assert_eq!(c.position_text(), "差異 3 / 3");
        // Moving the cursor clears the current difference; navigation continues from the cursor
        let off = c.panes[0].doc.buf.offset_of_line(2).unwrap();
        c.panes[0].doc.set_cursor(off, false);
        assert_eq!(c.position_text(), "差異 3 處");
        c.nav(Nav::Prev);
        assert_eq!(c.position_text(), "差異 1 / 3");
    }

    #[test]
    fn search_uses_focused_pane() {
        let mut c = open("find", "a\nb\n", "x\nneedle\n");
        c.focus = 1;
        let (d, _) = c.focused();
        d.last_search = "needle".into();
        assert!(d.find_next(true).is_ok());
        assert_eq!(c.panes[1].cursor_line(), 1);
        assert_eq!(c.panes[0].doc.cursor, 0);
        assert_eq!(c.focused_doc().name, "b.txt");
    }

    #[test]
    fn empty_then_open_each_side() {
        let d = dir("empty");
        let (pa, pb) = (d.join("a.txt"), d.join("b.txt"));
        std::fs::write(&pa, "a\nb\n").unwrap();
        std::fs::write(&pb, "a\nc\n").unwrap();
        let mut c = Compare::empty(2, Options::default(), false);
        assert_eq!(c.position_text(), "請貼上文字或開啟檔案");
        c.set_file(1, &pb).unwrap();
        // One side only: no diff yet
        assert!(!c.pairs[0].open && c.pairs[0].diff.hunks.is_empty());
        assert!(!c.is_open(0) && c.is_open(1));
        c.set_file(0, &pa).unwrap();
        assert_eq!(c.position_text(), "差異 1 處");
        assert_eq!(c.title(), "a.txt ↔ b.txt");
        // Close one side: back to an empty pane, no diff
        c.clear(0);
        assert!(!c.is_open(0) && c.is_open(1));
        assert!(!c.pairs[0].open && c.pairs[0].diff.hunks.is_empty());
        assert_eq!(c.position_text(), "請貼上文字或開啟檔案");
    }

    #[test]
    fn overscroll_only_with_different_tail() {
        let over = |a: &str, b: &str| {
            let mut c = Compare::empty(2, Options::default(), false);
            c.panes[0].doc.insert(a.as_bytes());
            c.panes[1].doc.insert(b.as_bytes());
            c.rediff();
            c.panes[0].overscroll
        };
        // Same end, extra line at the top
        assert!(!over("a\nb\nc\n", "x\na\nb\nc\n"));
        // Re-indented lines with an extra line at the top: the last lines are paired
        assert!(!over("  a\n  b\n  end\n", "top\n    a\n    b\n    end\n"));
        // Extra lines at the end
        assert!(over("a\nb\n", "a\nb\nc\nd\n"));
        // Same line counts
        assert!(!over("a\nb\n", "a\nc\n"));
        // Different last line
        assert!(over("a\nb\n", "a\nb\nx\n"));
    }

    #[test]
    fn pasted_text_compares_without_files() {
        let mut c = Compare::empty(2, Options::default(), false);
        assert!(!c.panes[0].doc.read_only && !c.is_open(0));
        c.panes[0].doc.insert(b"a\nb\n");
        c.rediff();
        // Text on one side only: not compared yet
        assert!(c.is_open(0) && !c.pairs[0].open);
        c.panes[1].doc.insert(b"a\nc\n");
        c.rediff();
        assert_eq!(c.position_text(), "差異 1 處");
        // Untitled text is not asked about; closing clears it
        assert!(!c.any_dirty());
        c.clear(0);
        assert!(!c.is_open(0) && !c.pairs[0].open);
    }

    #[test]
    fn copy_hunk_and_undo() {
        // Change, delete, insert
        let mut c = open("copy", "a\nb\nc\nd\ne\n", "a\nB\nc\ne\nf\n");
        let ch = c.changes();
        assert_eq!(ch.len(), 3);
        // Change: right -> left
        let m = c.copy(0, 1, Some(ch[0].1));
        assert!(m.contains("左邊"), "{m}");
        assert_eq!(content(&c, 0), "a\nB\nc\nd\ne\n");
        assert_eq!(c.focus_side(), 0, "undo goes to the changed pane");
        // Undo restores in one step
        assert!(c.panes[0].doc.undo());
        assert_eq!(content(&c, 0), "a\nb\nc\nd\ne\n");
        // All left -> right from the focused (left) pane: right becomes identical
        c.copy_dir(true, true);
        assert_eq!(content(&c, 1), "a\nb\nc\nd\ne\n");
        c.rediff();
        assert_eq!(c.pairs[0].diff.change_count(), 0);
        assert!(c.panes[1].doc.undo());
        assert_eq!(content(&c, 1), "a\nB\nc\ne\nf\n");
    }

    #[test]
    fn copy_keeps_newline_style_and_final_newline() {
        // Left CRLF, right LF without final newline
        let mut c = open("nl", "x\r\ny\r\nz\r\n", "x\nq\nz");
        c.copy(0, 0, None);
        assert_eq!(content(&c, 1), "x\ny\nz");
        // Append after a last line without newline
        let mut c = open("nl2", "x\ny\n", "x");
        c.copy(0, 0, None);
        assert_eq!(content(&c, 1), "x\ny");
        // Replacing the tail: the result equals the source, missing final newline included
        let mut c = open("nl3", "a\nb", "a\nc\nd\n");
        c.copy(0, 0, None);
        assert_eq!(content(&c, 1), "a\nb");
        // Copying a middle hunk keeps the line break before the following content
        let mut c = open("nl4", "a\nX\nz", "a\nY\nz");
        c.copy(0, 0, None);
        assert_eq!(content(&c, 1), "a\nX\nz");
    }

    #[test]
    fn read_only_side_is_not_changed() {
        let mut c = open("ro", "a\n", "b\n");
        c.toggle_read_only(1);
        let m = c.copy(0, 0, None);
        assert!(m.contains("唯讀"), "{m}");
        assert_eq!(content(&c, 1), "b\n");
    }

    #[test]
    fn save_in_original_encoding() {
        use encoding_rs::BIG5;
        let d = dir("save");
        let (pa, pb) = (d.join("a.txt"), d.join("b.txt"));
        let big5 = Enc { encoding: BIG5, bom: false };
        std::fs::write(&pa, encoding::encode("中文一\r\n中文二\r\n", big5).unwrap()).unwrap();
        std::fs::write(&pb, "中文一\n中文三\n").unwrap();
        let mut c = Compare::open(&[&pa, &pb], Options { ignore_eol: true, ..Options::default() }, false).unwrap();
        assert_eq!(c.panes[0].enc, big5);
        c.copy(0, 1, None);
        assert!(c.any_dirty());
        assert!(c.save(0, false).unwrap().is_some());
        assert!(!c.any_dirty());
        // Written back as Big5 with CRLF
        let back = std::fs::read(&pa).unwrap();
        assert_eq!(back, encoding::encode("中文一\r\n中文三\r\n", big5).unwrap());
    }

    #[test]
    fn swap_sides() {
        let mut c = open("swap", "a\nb\n", "a\nb\nc\n");
        assert_eq!(c.pairs[0].diff.hunks.last().unwrap().kind, Kind::Insert);
        c.swap();
        assert_eq!(c.pairs[0].diff.hunks.last().unwrap().kind, Kind::Delete);
        assert_eq!(c.panes[0].doc.name, "b.txt");
    }

    #[test]
    fn three_panes() {
        // B differs from A at line 1, from C at line 3 and at line 1 (both)
        let mut c = open_n("three", &["a\nX\nc\nd\n", "a\nb\nc\nd\n", "a\nY\nc\nD\ne\n"]);
        assert_eq!(c.pairs.len(), 2);
        assert_eq!(c.pairs[0].changes(), 1);
        assert_eq!(c.pairs[1].changes(), 2);
        // Marks of the middle pane against both neighbours
        assert_eq!(c.panes[1].marks[0][1], Mark::Changed);
        assert_eq!(c.panes[1].marks[1][1], Mark::Changed);
        assert_eq!(c.panes[1].marks[0][3], Mark::Same);
        assert_eq!(c.panes[1].marks[1][3], Mark::Changed);
        // Navigation in base (middle) lines: line 1 (left pair first), line 1 (right pair), line 3
        let ch = c.changes();
        assert_eq!(ch, vec![(0, 1), (1, 1), (1, 3)]);
        c.nav(Nav::First);
        assert_eq!(c.position_text(), "差異 1 / 3");
        c.nav(Nav::Next);
        c.nav(Nav::Next);
        assert_eq!(c.position_text(), "差異 3 / 3");
        assert_eq!(c.panes[2].cursor_line(), 3);
        assert!(c.status().contains("左↔中 1 處、中↔右 2 處"), "{}", c.status());
        // Copy the current difference (middle↔right, line 3) from right to middle
        c.copy_dir(false, false);
        assert_eq!(content(&c, 1), "a\nb\nc\nD\ne\n");
        // Line mapping across two pairs
        c.rediff();
        assert_eq!(c.map_pane(0, 2, 2), 2);
        assert_eq!(c.title(), "a.txt ↔ b.txt ↔ c.txt");
    }

    #[test]
    fn switch_two_and_three_panes() {
        let mut c = open("switch", "a\n", "b\n");
        assert!(c.set_three(true));
        assert_eq!(c.pane_count(), 3);
        assert!(!c.is_open(2) && !c.pairs[1].open);
        assert_eq!(c.widths().len(), 3);
        // Only the open pair is counted
        assert!(c.status().contains("中↔右 未開啟"), "{}", c.status());
        assert!(c.set_three(false));
        assert_eq!(c.pane_count(), 2);
        assert_eq!(c.pairs.len(), 1);
    }

    #[test]
    fn widths_are_normalized() {
        assert_eq!(norm_widths(&[0.5, 0.5], 3), vec![1.0 / 3.0; 3]);
        let w = norm_widths(&[0.0, 2.0], 2);
        assert!((w[0] - 0.1 / 2.1).abs() < 1e-6 && (w.iter().sum::<f32>() - 1.0).abs() < 1e-6);
    }

    fn merge_files(tag: &str, base: &str, theirs: &str, mine: &str) -> (Compare, std::path::PathBuf) {
        let d = dir(tag);
        let p = |n: &str, t: &str| {
            let f = d.join(n);
            std::fs::write(&f, t).unwrap();
            f
        };
        let (b, t, m) = (p("base.txt", base), p("theirs.txt", theirs), p("mine.txt", mine));
        let out = d.join("merged.txt");
        let _ = std::fs::remove_file(&out);
        (Compare::merge_open(&t, &b, &m, &out, Options::default(), false).unwrap(), out)
    }

    #[test]
    fn merge_resolve_undo_and_save() {
        // theirs changes line 1, mine adds a line at the end; both change line 3
        let (mut c, out) = merge_files("merge", "a\nb\nc\nd\n", "A\nb\nT\nd\n", "a\nb\nM\nd\ne\n");
        assert!(c.is_merge());
        assert_eq!(c.panes[1].text(), "A\nb\nc\nd\ne\n");
        assert_eq!(c.conflict_counts(), (1, 0));
        assert!(c.panes[0].doc.read_only && c.panes[2].doc.read_only && !c.panes[1].doc.read_only);
        // Opening selects the first conflict
        assert_eq!(c.panes[1].cursor_line(), 2);
        assert_eq!(c.panes[1].hot, vec![2..3]);
        assert!(c.any_dirty());

        c.resolve(Pick::TheirsMine);
        assert_eq!(c.panes[1].text(), "A\nb\nT\nM\nd\ne\n");
        assert_eq!(c.conflict_counts(), (1, 1));
        assert!(c.panes[1].hot.is_empty());
        // Undo: the conflict is back
        c.panes[1].doc.undo();
        c.rediff();
        assert_eq!(c.panes[1].text(), "A\nb\nc\nd\ne\n");
        assert_eq!(c.conflict_counts(), (1, 0));

        // A manual edit above moves the conflict; editing inside resolves it
        let d = &mut c.panes[1].doc;
        d.set_cursor(0, false);
        d.insert(b"top\n");
        c.rediff();
        assert_eq!(c.panes[1].hot, vec![3..4]);
        let off = c.panes[1].line_off(3);
        let d = &mut c.panes[1].doc;
        d.set_cursor(off, false);
        d.insert(b"x");
        c.rediff();
        assert_eq!(c.conflict_counts(), (1, 1));

        assert!(!c.merge_saved());
        c.save(1, false).unwrap();
        assert!(c.merge_saved() && !c.any_dirty());
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "top\nA\nb\nxc\nd\ne\n");
    }

    #[test]
    fn merge_without_conflicts_is_written_unchanged() {
        let (mut c, out) = merge_files("merge_clean", "a\nb\n", "a\nb\nt\n", "m\na\nb\n");
        assert_eq!(c.conflict_counts(), (0, 0));
        assert_eq!(c.merge_status(), "沒有衝突（自動合併 2 處）");
        assert!(c.resolve(Pick::Theirs).contains("游標不在衝突上"));
        c.save(1, false).unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "m\na\nb\nt\n");
    }
}
