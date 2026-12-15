//! Diff engine: line diff of two texts; changed hunks then pair "modified" lines for intra-line diffs.
//!
//! - Line diff uses Histogram (same as `git diff --histogram`): the many `}` and blank lines in code
//!   are not used as anchors, giving more readable results than Myers. Each line is normalized by the options and interned to an integer id first.
//! - The result is a sequence of hunks (`Hunk`) covering all lines of both texts without gaps, including equal hunks,
//!   used directly by the connecting bands, synchronized scrolling and diff navigation.
//! - Within a changed hunk, line similarity is computed per word / single symbol, and dynamic programming picks
//!   the in-order pairing with the highest total similarity (whitespace not counted); the hunk is then split so
//!   paired lines face each other 1:1 and unpaired lines become insert / delete hunks; paired lines get intra-line diffs.
//! - Time-limited (`DEADLINE`): extreme inputs return a coarser but correct result instead of freezing the UI.

use similar::{capture_diff_slices, capture_diff_slices_deadline, Algorithm, DiffOp};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

/// Time limit for the line diff
const DEADLINE: Duration = Duration::from_millis(500);
/// Minimum similarity (0–1) for two lines to count as "the same line, modified"
const PAIR_MIN_SIM: f32 = 0.4;
/// If left lines × right lines of a changed hunk exceed this, skip optimal pairing and pair in order
const PAIR_MAX_CELLS: usize = 40_000;

/// Whitespace comparison mode
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Whitespace {
    /// Whitespace must match
    #[default]
    Compare,
    /// Ignore leading and trailing whitespace
    Ends,
    /// Ignore all whitespace
    All,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub whitespace: Whitespace,
    pub ignore_case: bool,
    /// Ignore line endings (CRLF / LF / missing final newline)
    pub ignore_eol: bool,
    /// Ignore blank lines (whitespace-only lines count as blank): extra blank lines on one side are not differences
    pub ignore_blank: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Equal under the options. With ignore-blank, the two sides may have different line counts
    Equal,
    /// Right side only (left range empty)
    Insert,
    /// Left side only (right range empty)
    Delete,
    /// Both sides, different content
    Change,
}

/// A paired line in a changed hunk: spans are byte ranges of the differing parts (excluding the line ending)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinePair {
    pub left: usize,
    pub right: usize,
    pub left_spans: Vec<Range<usize>>,
    pub right_spans: Vec<Range<usize>>,
}

/// A hunk: one line range per side (0-based, half-open)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub kind: Kind,
    pub left: Range<usize>,
    pub right: Range<usize>,
    /// Change only: paired lines (sorted by line). Unpaired lines are entirely different
    pub pairs: Vec<LinePair>,
}

#[derive(Clone, Debug, Default)]
pub struct Diff {
    /// Covers all lines of both sides in order without gaps
    pub hunks: Vec<Hunk>,
    /// Line diff hit the time limit (result correct but not necessarily minimal)
    pub timed_out: bool,
}

impl Diff {
    /// Hunks that differ (for diff navigation)
    pub fn changes(&self) -> impl Iterator<Item = &Hunk> {
        self.hunks.iter().filter(|h| h.kind != Kind::Equal)
    }

    pub fn change_count(&self) -> usize {
        self.changes().count()
    }
}

/// Split into lines, each keeping its line ending (the last may have none)
pub fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Line content and line ending
pub fn split_eol(line: &str) -> (&str, &str) {
    if let Some(b) = line.strip_suffix("\r\n") {
        (b, "\r\n")
    } else if let Some(b) = line.strip_suffix('\n') {
        (b, "\n")
    } else {
        (line, "")
    }
}

/// Line content normalized by the options (equal = treated as the same line)
fn line_key<'a>(line: &'a str, o: &Options) -> Cow<'a, str> {
    let (body, eol) = split_eol(line);
    let mut k: Cow<str> = match o.whitespace {
        Whitespace::Compare => body.into(),
        Whitespace::Ends => body.trim().into(),
        Whitespace::All => body.chars().filter(|c| !c.is_whitespace()).collect::<String>().into(),
    };
    if o.ignore_case && k.chars().any(char::is_uppercase) {
        k = k.to_lowercase().into();
    }
    if !o.ignore_eol {
        k.to_mut().push_str(eol);
    }
    k
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Diff two texts
pub fn diff(a: &str, b: &str, o: &Options) -> Diff {
    diff_lines(&lines(a), &lines(b), o)
}

/// Diff two pre-split line lists (each with its line ending, see `lines`)
pub fn diff_lines(la: &[&str], lb: &[&str], o: &Options) -> Diff {
    // Lines taking part in the diff (blank lines skipped with ignore-blank) and their ids
    let keep = |l: &str| !(o.ignore_blank && is_blank(l));
    let ia: Vec<usize> = (0..la.len()).filter(|&i| keep(la[i])).collect();
    let ib: Vec<usize> = (0..lb.len()).filter(|&i| keep(lb[i])).collect();
    fn intern<'a>(ids: &mut HashMap<Cow<'a, str>, u32>, l: &'a str, o: &Options) -> u32 {
        let n = ids.len() as u32;
        *ids.entry(line_key(l, o)).or_insert(n)
    }
    let mut ids = HashMap::new();
    let ka: Vec<u32> = ia.iter().map(|&i| intern(&mut ids, la[i], o)).collect();
    let kb: Vec<u32> = ib.iter().map(|&i| intern(&mut ids, lb[i], o)).collect();

    let deadline = Instant::now() + DEADLINE;
    let sig = |ix: &[usize], l: &[&str]| -> Vec<bool> { ix.iter().map(|&i| significant(l[i])).collect() };
    let ops = align(&ka, &kb, &sig(&ia, la), &sig(&ib, lb), deadline);
    let timed_out = Instant::now() >= deadline;

    // Original line number of the k-th participating line; total line count when k is past the end
    let orig = |ix: &[usize], k: usize, total: usize| ix.get(k).copied().unwrap_or(total);
    let mut b = Builder::default();
    let mut i = 0;
    while i < ops.len() {
        if ops[i].eq {
            // Equal hunk extends up to the next participating line: skipped blank lines in between belong here
            b.equal_until(orig(&ia, ops[i].a.end, la.len()), orig(&ib, ops[i].b.end, lb.len()));
            i += 1;
            continue;
        }
        // Merge adjacent delete / insert / replace into one hunk
        let (fa, fb) = (ops[i].a.start, ops[i].b.start);
        let (mut ea, mut eb) = (fa, fb);
        while i < ops.len() && !ops[i].eq {
            ea = ops[i].a.end;
            eb = ops[i].b.end;
            i += 1;
        }
        // Changed hunk spans only the first to last participating line; skipped blank lines before it count as equal
        let tight = |ix: &[usize], r: Range<usize>, cur: usize| if r.is_empty() { cur..cur } else { ix[r.start]..ix[r.end - 1] + 1 };
        let ra = tight(&ia, fa..ea, b.oa);
        let rb = tight(&ib, fb..eb, b.ob);
        b.equal_until(ra.start, rb.start);
        b.push(false, ra, rb);
    }
    b.equal_until(la.len(), lb.len());

    let mut hunks = Vec::with_capacity(b.hunks.len());
    for mut h in b.hunks {
        h.kind = changed_kind(h.kind, &h.left, &h.right);
        if h.kind == Kind::Change {
            let pairs = pair_lines(la, h.left.clone(), lb, h.right.clone(), o);
            split_change(&h.left, &h.right, pairs, &mut hunks);
        } else {
            hunks.push(h);
        }
    }
    Diff { hunks, timed_out }
}

fn changed_kind(kind: Kind, a: &Range<usize>, b: &Range<usize>) -> Kind {
    match (kind, a.is_empty(), b.is_empty()) {
        (Kind::Equal, _, _) => Kind::Equal,
        (_, true, _) => Kind::Insert,
        (_, _, true) => Kind::Delete,
        _ => Kind::Change,
    }
}

/// Split a changed hunk at its paired lines: runs of consecutive pairs become 1:1 change hunks,
/// unpaired lines between them become insert / delete / unpaired change hunks
fn split_change(ra: &Range<usize>, rb: &Range<usize>, pairs: Vec<LinePair>, out: &mut Vec<Hunk>) {
    let (mut ca, mut cb) = (ra.start, rb.start);
    let mut run: Option<Hunk> = None;
    for p in pairs {
        if let Some(h) = run.as_mut().filter(|h| h.left.end == p.left && h.right.end == p.right) {
            h.left.end += 1;
            h.right.end += 1;
            h.pairs.push(p);
            continue;
        }
        out.extend(run.take());
        if ca < p.left || cb < p.right {
            out.push(Hunk { kind: changed_kind(Kind::Change, &(ca..p.left), &(cb..p.right)), left: ca..p.left, right: cb..p.right, pairs: Vec::new() });
        }
        (ca, cb) = (p.left + 1, p.right + 1);
        run = Some(Hunk { kind: Kind::Change, left: p.left..ca, right: p.right..cb, pairs: vec![p] });
    }
    if let Some(h) = run {
        (ca, cb) = (h.left.end, h.right.end);
        out.push(h);
    }
    if ca < ra.end || cb < rb.end {
        out.push(Hunk { kind: changed_kind(Kind::Change, &(ca..ra.end), &(cb..rb.end)), left: ca..ra.end, right: cb..rb.end, pairs: Vec::new() });
    }
}

/// A run of equal or differing lines (indices into the participating-line keys)
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seg {
    eq: bool,
    a: Range<usize>,
    b: Range<usize>,
}

/// Line with a letter or digit; lines of only braces / punctuation / whitespace are trivial
fn significant(line: &str) -> bool {
    line.chars().any(char::is_alphanumeric)
}

fn histogram(ka: &[u32], kb: &[u32], da: usize, db: usize, deadline: Instant, out: &mut Vec<Seg>) {
    for op in capture_diff_slices_deadline(Algorithm::Histogram, ka, kb, Some(deadline)) {
        let (a, b) = (op.old_range(), op.new_range());
        let eq = matches!(op, DiffOp::Equal { .. });
        out.push(Seg { eq, a: a.start + da..a.end + da, b: b.start + db..b.end + db });
    }
}

/// Line alignment: match significant lines first, then diff all lines in the gaps between those anchors,
/// so blank lines and lone braces cannot pull the alignment away from real code
fn align(ka: &[u32], kb: &[u32], sa: &[bool], sb: &[bool], deadline: Instant) -> Vec<Seg> {
    let pa: Vec<usize> = (0..ka.len()).filter(|&i| sa[i]).collect();
    let pb: Vec<usize> = (0..kb.len()).filter(|&i| sb[i]).collect();
    let sig_a: Vec<u32> = pa.iter().map(|&i| ka[i]).collect();
    let sig_b: Vec<u32> = pb.iter().map(|&i| kb[i]).collect();
    let mut anchors = Vec::new();
    for op in capture_diff_slices_deadline(Algorithm::Histogram, &sig_a, &sig_b, Some(deadline)) {
        if let DiffOp::Equal { old_index, new_index, len } = op {
            anchors.extend((0..len).map(|j| (pa[old_index + j], pb[new_index + j])));
        }
    }
    let mut out = Vec::new();
    let (mut ca, mut cb) = (0, 0);
    for (a, b) in anchors.into_iter().chain([(ka.len(), kb.len())]) {
        histogram(&ka[ca..a], &kb[cb..b], ca, cb, deadline, &mut out);
        if a < ka.len() {
            out.push(Seg { eq: true, a: a..a + 1, b: b..b + 1 });
        }
        (ca, cb) = (a + 1, b + 1);
    }
    out
}

/// Build hunks in order, merging adjacent equal hunks
#[derive(Default)]
struct Builder {
    hunks: Vec<Hunk>,
    oa: usize,
    ob: usize,
}

impl Builder {
    fn equal_until(&mut self, ea: usize, eb: usize) {
        self.push(true, self.oa..ea, self.ob..eb);
    }

    fn push(&mut self, equal: bool, ra: Range<usize>, rb: Range<usize>) {
        debug_assert!(ra.start == self.oa && rb.start == self.ob);
        if ra.is_empty() && rb.is_empty() {
            return;
        }
        self.oa = ra.end;
        self.ob = rb.end;
        if let Some(last) = self.hunks.last_mut().filter(|h| equal && h.kind == Kind::Equal) {
            last.left.end = ra.end;
            last.right.end = rb.end;
            return;
        }
        // Kind of changed hunks is decided after building; use Change as placeholder
        let kind = if equal { Kind::Equal } else { Kind::Change };
        self.hunks.push(Hunk { kind, left: ra, right: rb, pairs: Vec::new() });
    }
}

// ---------- intra-line diff ----------

/// Intra-line token: run of alphanumerics / underscore, run of whitespace, or a single other char (including CJK)
struct Tok<'a> {
    key: Cow<'a, str>,
    range: Range<usize>,
}

fn tokens<'a>(s: &'a str, o: &Options) -> Vec<Tok<'a>> {
    fn class(c: char) -> u8 {
        if c.is_whitespace() {
            0
        } else if c.is_ascii_alphanumeric() || c == '_' {
            1
        } else {
            2
        }
    }
    let mut out = Vec::new();
    let mut it = s.char_indices().peekable();
    while let Some((st, c)) = it.next() {
        let cl = class(c);
        let mut end = st + c.len_utf8();
        if cl != 2 {
            while let Some(&(p, d)) = it.peek() {
                if class(d) != cl {
                    break;
                }
                end = p + d.len_utf8();
                it.next();
            }
        }
        let skip = cl == 0
            && match o.whitespace {
                Whitespace::Compare => false,
                Whitespace::All => true,
                Whitespace::Ends => st == 0 || end == s.len(),
            };
        if skip {
            continue;
        }
        let t = &s[st..end];
        let key = if o.ignore_case { Cow::Owned(t.to_lowercase()) } else { Cow::Borrowed(t) };
        out.push(Tok { key, range: st..end });
    }
    out
}

fn tok_ops(a: &[Tok], b: &[Tok]) -> Vec<DiffOp> {
    let ka: Vec<&str> = a.iter().map(|t| t.key.as_ref()).collect();
    let kb: Vec<&str> = b.iter().map(|t| t.key.as_ref()).collect();
    capture_diff_slices(Algorithm::Myers, &ka, &kb)
}

/// Similarity 0–1: equal non-whitespace bytes × 2 / non-whitespace bytes of both sides
fn similarity(a: &[Tok], b: &[Tok]) -> f32 {
    let size = |t: &Tok| if t.key.trim().is_empty() { 0 } else { t.range.len() };
    let len = |t: &[Tok]| t.iter().map(size).sum::<usize>();
    let total = len(a) + len(b);
    if total == 0 {
        return 1.0;
    }
    let same: usize = tok_ops(a, b)
        .iter()
        .filter_map(|op| match *op {
            DiffOp::Equal { old_index, len, .. } => Some(a[old_index..old_index + len].iter().map(size).sum::<usize>()),
            _ => None,
        })
        .sum();
    (same * 2) as f32 / total as f32
}

/// Differing parts of two lines (byte ranges, adjacent ones merged)
fn spans(a: &[Tok], b: &[Tok]) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    fn add(v: &mut Vec<Range<usize>>, toks: &[Tok], r: Range<usize>) {
        for t in &toks[r] {
            match v.last_mut() {
                Some(last) if last.end == t.range.start => last.end = t.range.end,
                _ => v.push(t.range.clone()),
            }
        }
    }
    let (mut sa, mut sb) = (Vec::new(), Vec::new());
    for op in tok_ops(a, b) {
        if !matches!(op, DiffOp::Equal { .. }) {
            add(&mut sa, a, op.old_range());
            add(&mut sb, b, op.new_range());
        }
    }
    (sa, sb)
}

/// Pair "modified" lines within a changed hunk: in order, maximizing total similarity
fn pair_lines(la: &[&str], ra: Range<usize>, lb: &[&str], rb: Range<usize>, o: &Options) -> Vec<LinePair> {
    let ta: Vec<Vec<Tok>> = ra.clone().map(|i| tokens(split_eol(la[i]).0, o)).collect();
    let tb: Vec<Vec<Tok>> = rb.clone().map(|j| tokens(split_eol(lb[j]).0, o)).collect();
    let (n, m) = (ta.len(), tb.len());
    let chosen: Vec<(usize, usize)> = if n * m > PAIR_MAX_CELLS {
        (0..n.min(m)).filter(|&k| similarity(&ta[k], &tb[k]) >= PAIR_MIN_SIM).map(|k| (k, k)).collect()
    } else {
        let sim: Vec<f32> = (0..n * m).map(|k| similarity(&ta[k / m], &tb[k % m])).collect();
        let s = |i: usize, j: usize| sim[i * m + j];
        // dp[i][j]: best total similarity for the first i left lines and first j right lines
        let w = m + 1;
        let mut dp = vec![0f32; (n + 1) * w];
        for i in 1..=n {
            for j in 1..=m {
                let mut best = dp[(i - 1) * w + j].max(dp[i * w + j - 1]);
                if s(i - 1, j - 1) >= PAIR_MIN_SIM {
                    best = best.max(dp[(i - 1) * w + j - 1] + s(i - 1, j - 1));
                }
                dp[i * w + j] = best;
            }
        }
        let mut v = Vec::new();
        let (mut i, mut j) = (n, m);
        while i > 0 && j > 0 {
            let cur = dp[i * w + j];
            if s(i - 1, j - 1) >= PAIR_MIN_SIM && cur == dp[(i - 1) * w + j - 1] + s(i - 1, j - 1) {
                v.push((i - 1, j - 1));
                i -= 1;
                j -= 1;
            } else if cur == dp[(i - 1) * w + j] {
                i -= 1;
            } else {
                j -= 1;
            }
        }
        v.reverse();
        v
    };
    chosen
        .into_iter()
        .map(|(i, j)| {
            let (left_spans, right_spans) = spans(&ta[i], &tb[j]);
            LinePair { left: ra.start + i, right: rb.start + j, left_spans, right_spans }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    /// (kind, left range, right range)
    fn shape(d: &Diff) -> Vec<(Kind, Range<usize>, Range<usize>)> {
        d.hunks.iter().map(|h| (h.kind, h.left.clone(), h.right.clone())).collect()
    }

    /// Hunks cover all lines in order without gaps; equal hunks (without ignore-blank) normalize equal line by line; changed hunks neither start nor end with an equal line
    fn check(a: &str, b: &str, o: &Options, d: &Diff) {
        let (la, lb) = (lines(a), lines(b));
        let (mut pa, mut pb) = (0, 0);
        for (k, h) in d.hunks.iter().enumerate() {
            assert_eq!((h.left.start, h.right.start), (pa, pb), "hunks not contiguous");
            assert!(!(h.left.is_empty() && h.right.is_empty()), "empty hunk");
            pa = h.left.end;
            pb = h.right.end;
            if h.kind == Kind::Equal {
                if k > 0 {
                    assert_ne!(d.hunks[k - 1].kind, Kind::Equal, "adjacent equal hunks must be merged");
                }
                if !o.ignore_blank {
                    assert_eq!(h.left.len(), h.right.len());
                    for (i, j) in h.left.clone().zip(h.right.clone()) {
                        assert_eq!(line_key(la[i], o), line_key(lb[j], o));
                    }
                }
            } else {
                for p in &h.pairs {
                    assert!(h.left.contains(&p.left) && h.right.contains(&p.right));
                }
                assert!(h.pairs.windows(2).all(|w| w[0].left < w[1].left && w[0].right < w[1].right), "pairs must be in order");
            }
        }
        assert_eq!((pa, pb), (la.len(), lb.len()), "not all lines covered");
    }

    fn run(a: &str, b: &str, o: &Options) -> Diff {
        let d = diff(a, b, o);
        check(a, b, o, &d);
        d
    }

    #[test]
    fn basic_kinds() {
        let o = Options::default();
        let d = run("a\nb\nc\nd\n", "a\nB\nc\nd\ne\n", &o);
        assert_eq!(
            shape(&d),
            vec![(Kind::Equal, 0..1, 0..1), (Kind::Change, 1..2, 1..2), (Kind::Equal, 2..4, 2..4), (Kind::Insert, 4..4, 4..5)]
        );
        let d = run("a\nx\ny\nb\n", "a\nb\n", &o);
        assert_eq!(shape(&d), vec![(Kind::Equal, 0..1, 0..1), (Kind::Delete, 1..3, 1..1), (Kind::Equal, 3..4, 1..2)]);
        assert_eq!(d.change_count(), 1);
        // empty files
        assert!(run("", "", &o).hunks.is_empty());
        assert_eq!(shape(&run("", "a\nb", &o)), vec![(Kind::Insert, 0..0, 0..2)]);
        assert_eq!(shape(&run("a\n", "", &o)), vec![(Kind::Delete, 0..1, 0..0)]);
    }

    #[test]
    fn random_texts_are_fully_covered() {
        let words = ["{", "}", "", "  x = 1;", "y();", "return z;", "fn f() {", "\t// note"];
        let mut s = 12345;
        for round in 0..300 {
            let gen = |s: &mut u64| {
                let n = rnd(s) % 30;
                let mut t = String::new();
                for _ in 0..n {
                    t.push_str(words[(rnd(s) % words.len() as u64) as usize]);
                    t.push_str(if rnd(s) % 5 == 0 { "\r\n" } else { "\n" });
                }
                if rnd(s) % 3 == 0 {
                    t.pop(); // no newline at EOF
                }
                t
            };
            let (a, b) = (gen(&mut s), gen(&mut s));
            let o = Options {
                whitespace: [Whitespace::Compare, Whitespace::Ends, Whitespace::All][round % 3],
                ignore_case: round % 2 == 0,
                ignore_eol: round % 4 < 2,
                ignore_blank: round % 5 == 0,
            };
            run(&a, &b, &o);
            // Compared with itself: all equal
            assert_eq!(run(&a, &a, &o).change_count(), 0);
        }
    }

    #[test]
    fn ignore_options() {
        let o = Options::default();
        // whitespace
        assert_eq!(run("a b\n", "a  b \n", &o).change_count(), 1);
        let ends = Options { whitespace: Whitespace::Ends, ..o };
        assert_eq!(run("  a b\n", "a b  \n", &ends).change_count(), 0);
        assert_eq!(run("a b\n", "a  b\n", &ends).change_count(), 1, "inner whitespace still compared");
        let all = Options { whitespace: Whitespace::All, ..o };
        assert_eq!(run("f(a, b)\n", "f( a,b )\n", &all).change_count(), 0);
        // case
        assert_eq!(run("Foo\n", "foo\n", &o).change_count(), 1);
        assert_eq!(run("Foo\n", "foo\n", &Options { ignore_case: true, ..o }).change_count(), 0);
        // Line endings (including missing final newline)
        assert_eq!(shape(&run("a\r\nb\n", "a\nb", &o)), vec![(Kind::Change, 0..2, 0..2)]);
        assert_eq!(run("a\r\nb\n", "a\nb", &Options { ignore_eol: true, ..o }).change_count(), 0);
        // Blank lines: extra blank lines on one side are not differences and belong to equal hunks
        let blank = Options { ignore_blank: true, ..o };
        let d = run("a\n\n\nb\nc\n", "a\nb\n  \nc\nX\n", &blank);
        assert_eq!(shape(&d), vec![(Kind::Equal, 0..5, 0..4), (Kind::Insert, 5..5, 4..5)]);
        assert_eq!(run("a\n", "\n\na\n\n", &blank).change_count(), 0);
        // Changed hunks exclude surrounding blank lines
        let d = run("a\n\nx\n\nb\n", "a\ny\nb\n", &blank);
        assert_eq!(shape(&d), vec![(Kind::Equal, 0..2, 0..1), (Kind::Change, 2..3, 1..2), (Kind::Equal, 3..5, 2..3)]);
    }

    #[test]
    fn histogram_keeps_functions_together() {
        // Adding a function between two functions: one insert hunk, not fragmented by "}"
        let a = "fn a() {\n    1\n}\n\nfn c() {\n    3\n}\n";
        let b = "fn a() {\n    1\n}\n\nfn b() {\n    2\n}\n\nfn c() {\n    3\n}\n";
        let d = run(a, b, &Options::default());
        assert_eq!(d.change_count(), 1);
        let h = d.changes().next().unwrap();
        assert_eq!(h.kind, Kind::Insert);
        assert_eq!(h.right.len(), 4);

        // Removed function before a changed one: align on the unique signature, not on "}" / blank lines
        let a = "int old(void) {\n    return 42;\n}\n\nint main(void) {\n    a = 3;\n    return 0;\n}\n";
        let b = "int main(void) {\n    a = 4;\n    return 1;\n}\n\nvoid unused(void) {}\n";
        let d = run(a, b, &Options::default());
        assert_eq!(
            shape(&d),
            vec![
                (Kind::Delete, 0..4, 0..0),
                (Kind::Equal, 4..5, 0..1),
                (Kind::Change, 5..7, 1..3),
                (Kind::Equal, 7..8, 3..4),
                (Kind::Insert, 8..8, 4..6),
            ]
        );
    }

    #[test]
    fn inline_spans() {
        let d = run("let x = foo(1);\n", "let y = foo(22);\n", &Options::default());
        let p = &d.hunks[0].pairs[0];
        let a = "let x = foo(1);";
        let b = "let y = foo(22);";
        let show = |s: &str, v: &[Range<usize>]| v.iter().map(|r| s[r.clone()].to_string()).collect::<Vec<_>>();
        assert_eq!(show(a, &p.left_spans), ["x", "1"]);
        assert_eq!(show(b, &p.right_spans), ["y", "22"]);
        // CJK: ranges fall on char boundaries
        let d = run("說明：舊的\n", "說明：新的\n", &Options::default());
        let p = &d.hunks[0].pairs[0];
        assert_eq!(show("說明：舊的", &p.left_spans), ["舊"]);
        assert_eq!(show("說明：新的", &p.right_spans), ["新"]);
        // With ignore-whitespace, whitespace differences are not marked
        let all = Options { whitespace: Whitespace::All, ..Default::default() };
        let d = run("a = b+c\n", "a=b + d\n", &all);
        let p = &d.hunks[0].pairs[0];
        assert_eq!(show("a=b + d", &p.right_spans), ["d"]);
        // case
        let d = run("Foo bar\n", "foo baz\n", &Options { ignore_case: true, ..Default::default() });
        assert_eq!(show("foo baz", &d.hunks[0].pairs[0].right_spans), ["baz"]);
    }

    #[test]
    fn pairs_similar_lines_in_change_block() {
        // 2 left, 3 right: a brand-new line inserted in the middle, the lines around it slightly edited
        let a = "start\nint total = count + 1;\nreturn total * price;\nend\n";
        let b = "start\nint total = count + 2;\nlog(\"debug\");\nreturn total * cost;\nend\n";
        let d = run(a, b, &Options::default());
        // Split at the pairs: the log line has no counterpart and becomes an insert
        assert_eq!(
            shape(&d),
            vec![(Kind::Equal, 0..1, 0..1), (Kind::Change, 1..2, 1..2), (Kind::Insert, 2..2, 2..3), (Kind::Change, 2..3, 3..4), (Kind::Equal, 3..4, 4..5)]
        );
        let pairs: Vec<(usize, usize)> = d.changes().flat_map(|h| h.pairs.iter().map(|p| (p.left, p.right))).collect();
        assert_eq!(pairs, vec![(1, 1), (2, 3)]);
        // Completely different lines are not paired
        let d = run("aaaa bbbb\n", "1234 5678\n", &Options::default());
        assert!(d.hunks[0].pairs.is_empty());
    }

    #[test]
    fn reindented_text_with_extra_first_line_aligns() {
        let a = "root\n  Item 0\n    x: 1\n  Item 1\n";
        let b = "header\n  root\n    Item 0\n      x: 1\n    Item 1\n";
        let d = run(a, b, &Options::default());
        assert_eq!(shape(&d), vec![(Kind::Insert, 0..0, 0..1), (Kind::Change, 0..4, 1..5)]);
        assert_eq!(d.hunks[1].pairs.len(), 4);
    }

    #[test]
    fn real_source_file_speed() {
        // Real code file: change every 40th line, delete every 97th, insert every 113th
        let a = include_str!("../core/buffer.rs");
        let mut b = String::new();
        for (i, l) in lines(a).iter().enumerate() {
            if i % 97 == 5 {
                continue;
            }
            if i % 113 == 7 {
                b.push_str("    let inserted = 1;\n");
            }
            if i % 40 == 3 {
                b.push_str(&l.replace("self", "this"));
            } else {
                b.push_str(l);
            }
        }
        let t = Instant::now();
        let d = run(a, &b, &Options::default());
        let el = t.elapsed();
        println!("{} 行，{} 個差異，{:.2?}", lines(a).len(), d.change_count(), el);
        assert!(!d.timed_out);
        assert!(el < Duration::from_secs(1));
    }

    #[test]
    fn big_change_block_falls_back_to_sequential_pairs() {
        let a: String = (0..300).map(|i| format!("value_{i} = old;\n")).collect();
        let b: String = (0..300).map(|i| format!("value_{i} = new;\n")).collect();
        let t = Instant::now();
        let d = run(&a, &b, &Options::default());
        assert_eq!(d.change_count(), 1);
        assert_eq!(d.hunks[0].pairs.len(), 300);
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}

