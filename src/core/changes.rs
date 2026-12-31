//! Change history of an editor document: line marks (unsaved / saved this session) and
//! deletion markers between lines. Stored as sorted ranges, so only changed lines take memory.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mark {
    Unsaved,
    Saved,
}

/// Line ranges [start, end) with a mark: sorted, disjoint, neighbors with the same mark merged
type Runs = Vec<(u64, u64, Mark)>;
/// Deletion markers on line boundaries (boundary k = top edge of line k): sorted, unique
type Dels = Vec<(u64, Mark)>;

/// Marks of `n` consecutive lines, positions relative to the first line; deletion markers on boundaries 0..=n
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Region {
    pub n: u64,
    lines: Runs,
    dels: Dels,
}

impl Region {
    fn line(&self, l: u64) -> Option<Mark> {
        find_run(&self.lines, l)
    }

    fn del(&self, b: u64) -> Option<Mark> {
        self.dels.iter().find(|d| d.0 == b).map(|d| d.1)
    }

    /// Every line and marker unsaved (undo past the save point: the text differs from the file)
    pub fn unsaved(&self) -> Region {
        Region {
            n: self.n,
            lines: if self.n > 0 { vec![(0, self.n, Mark::Unsaved)] } else { Vec::new() },
            dels: self.dels.iter().map(|d| (d.0, Mark::Unsaved)).collect(),
        }
    }
}

/// How an edit changed its lines (see `Changes::record`)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// Every resulting line changed
    Lines,
    /// The first resulting line is unchanged (break inserted at a line end)
    KeepTop,
    /// The last resulting line is unchanged (lines inserted at a line start)
    KeepBottom,
    /// Whole lines removed from a line start: marker above the remaining line
    DelAbove,
    /// Whole lines removed after a line end: marker below the remaining line
    DelBelow,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    lines: Runs,
    dels: Dels,
}

fn find_run(runs: &Runs, l: u64) -> Option<Mark> {
    let i = runs.partition_point(|r| r.1 <= l);
    runs.get(i).filter(|r| r.0 <= l).map(|r| r.2)
}

/// Append a run, merging with the previous one when they touch and match
fn push_run(out: &mut Runs, s: u64, e: u64, m: Mark) {
    if s >= e {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.1 == s && last.2 == m {
            last.1 = e;
            return;
        }
    }
    out.push((s, e, m));
}

/// Append the parts of runs within [a, b) shifted by delta; `i` walks forward through `src` across calls
fn copy_runs(src: &Runs, i: &mut usize, a: u64, b: u64, delta: i64, out: &mut Runs) {
    while *i < src.len() && src[*i].1 <= a {
        *i += 1;
    }
    let shift = |x: u64| (x as i64 + delta) as u64;
    for &(s, e, m) in src[*i..].iter().take_while(|r| r.0 < b) {
        push_run(out, shift(s.max(a)), shift(e.min(b)), m);
    }
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.dels.is_empty()
    }

    /// Mark of a 0-based line
    pub fn line(&self, l: u64) -> Option<Mark> {
        find_run(&self.lines, l)
    }

    /// Deletion marker on the top edge of line b
    pub fn del(&self, b: u64) -> Option<Mark> {
        let i = self.dels.partition_point(|d| d.0 < b);
        self.dels.get(i).filter(|d| d.0 == b).map(|d| d.1)
    }

    /// Marks of lines [l, l + n)
    pub fn extract(&self, l: u64, n: u64) -> Region {
        let end = l + n;
        let mut lines = Vec::new();
        let i = self.lines.partition_point(|r| r.1 <= l);
        for &(s, e, m) in self.lines[i..].iter().take_while(|r| r.0 < end) {
            push_run(&mut lines, s.max(l) - l, e.min(end) - l, m);
        }
        let j = self.dels.partition_point(|d| d.0 < l);
        let dels = self.dels[j..].iter().take_while(|d| d.0 <= end).map(|d| (d.0 - l, d.1)).collect();
        Region { n, lines, dels }
    }

    /// Replace the marks of lines [l, l + n_old) with r (r.n lines); later lines shift
    pub fn splice(&mut self, l: u64, n_old: u64, r: &Region) {
        let end = l + n_old;
        let shift = |x: u64| x - n_old + r.n;
        let mut lines = Vec::with_capacity(self.lines.len() + r.lines.len() + 1);
        for &(s, e, m) in self.lines.iter().take_while(|x| x.0 < l) {
            push_run(&mut lines, s, e.min(l), m);
        }
        for &(s, e, m) in &r.lines {
            push_run(&mut lines, l + s.min(r.n), l + e.min(r.n), m);
        }
        let i = self.lines.partition_point(|x| x.1 <= end);
        for &(s, e, m) in &self.lines[i..] {
            push_run(&mut lines, shift(s.max(end)), shift(e), m);
        }
        self.lines = lines;

        let mut dels: Dels = self.dels.iter().take_while(|d| d.0 < l).copied().collect();
        dels.extend(r.dels.iter().filter(|d| d.0 <= r.n).map(|d| (l + d.0, d.1)));
        let j = self.dels.partition_point(|d| d.0 <= end);
        dels.extend(self.dels[j..].iter().map(|d| (shift(d.0), d.1)));
        self.dels = dels;
    }

    /// An edit turned lines [l, l + old_n) into [l, l + new_n). Returns the marks before and after
    /// (stored in the undo step)
    pub fn record(&mut self, l: u64, old_n: u64, new_n: u64, shape: Shape) -> (Region, Region) {
        let shape = match shape {
            Shape::KeepTop | Shape::KeepBottom if new_n < 2 => Shape::Lines,
            s => s,
        };
        let old = self.extract(l, old_n);
        let top = old.line(0);
        let bottom = old.line(old_n.saturating_sub(1));
        let mut lines = Vec::new();
        let mut put = |s: u64, e: u64, m: Option<Mark>| {
            if let Some(m) = m {
                push_run(&mut lines, s, e, m);
            }
        };
        match shape {
            Shape::Lines => put(0, new_n, Some(Mark::Unsaved)),
            Shape::KeepTop => {
                put(0, 1, top);
                put(1, new_n, Some(Mark::Unsaved));
            }
            Shape::KeepBottom => {
                put(0, new_n - 1, Some(Mark::Unsaved));
                put(new_n - 1, new_n, bottom);
            }
            Shape::DelAbove => put(0, new_n, bottom),
            Shape::DelBelow => put(0, new_n, top),
        }
        let mut dels = Vec::new();
        if let Some(m) = old.del(0) {
            dels.push((0, m));
        }
        match shape {
            Shape::DelAbove => dels = vec![(0, Mark::Unsaved)],
            Shape::DelBelow => dels.push((1, Mark::Unsaved)),
            _ => {}
        }
        if let Some(m) = old.del(old_n) {
            if dels.last().is_none_or(|d| d.0 < new_n) {
                dels.push((new_n, m));
            }
        }
        let new = Region { n: new_n, lines, dels };
        self.splice(l, old_n, &new);
        (old, new)
    }

    /// Many edits at once (replace all), in one pass. Each span is (first old line, last old line,
    /// first new line, last new line), sorted; spans sharing a line are merged. Every resulting line is unsaved
    pub fn record_spans(&mut self, spans: &[(u64, u64, u64, u64)]) {
        let mut merged: Vec<(u64, u64, u64, u64)> = Vec::with_capacity(spans.len());
        for &s in spans {
            match merged.last_mut() {
                Some(p) if s.0 <= p.1 => {
                    p.1 = p.1.max(s.1);
                    p.3 = p.3.max(s.3);
                }
                _ => merged.push(s),
            }
        }
        let shift = |x: u64, d: i64| (x as i64 + d) as u64;
        let mut lines = Vec::with_capacity(self.lines.len() + merged.len());
        let mut i = 0;
        let (mut from, mut delta) = (0u64, 0i64);
        for &(o0, o1, n0, n1) in &merged {
            copy_runs(&self.lines, &mut i, from, o0, delta, &mut lines);
            push_run(&mut lines, n0, n1 + 1, Mark::Unsaved);
            from = o1 + 1;
            delta = n1 as i64 - o1 as i64;
        }
        copy_runs(&self.lines, &mut i, from, u64::MAX, delta, &mut lines);
        self.lines = lines;

        let mut dels = Vec::with_capacity(self.dels.len());
        let (mut k, mut delta) = (0, 0i64);
        for &(b, m) in &self.dels {
            while k < merged.len() && merged[k].1 < b {
                delta = merged[k].3 as i64 - merged[k].1 as i64;
                k += 1;
            }
            // Boundaries inside a span disappear
            if k < merged.len() && merged[k].0 < b {
                continue;
            }
            dels.push((shift(b, delta), m));
        }
        self.dels = dels;
    }

    /// Mark lines unsaved: sorted ranges [start, end), possibly overlapping
    pub fn mark_unsaved(&mut self, ranges: &[(u64, u64)]) {
        let mut lines = Vec::with_capacity(self.lines.len() + ranges.len());
        let mut i = 0;
        let mut from = 0;
        for &(s, e) in ranges {
            let s = s.max(from);
            if s >= e {
                continue;
            }
            copy_runs(&self.lines, &mut i, from, s, 0, &mut lines);
            push_run(&mut lines, s, e, Mark::Unsaved);
            from = e;
        }
        copy_runs(&self.lines, &mut i, from, u64::MAX, 0, &mut lines);
        self.lines = lines;
    }

    /// Saved: every unsaved mark becomes saved
    pub fn save(&mut self) {
        let old = std::mem::take(&mut self.lines);
        for (s, e, _) in old {
            push_run(&mut self.lines, s, e, Mark::Saved);
        }
        for d in &mut self.dels {
            d.1 = Mark::Saved;
        }
    }

    /// Unsaved marks only, as text: `s-e,s-e/b,b` (backups keep these; saved marks are dropped)
    pub fn to_text(&self) -> String {
        let lines: Vec<String> = self.lines.iter().filter(|r| r.2 == Mark::Unsaved).map(|r| format!("{}-{}", r.0, r.1)).collect();
        let dels: Vec<String> = self.dels.iter().filter(|d| d.1 == Mark::Unsaved).map(|d| d.0.to_string()).collect();
        format!("{}/{}", lines.join(","), dels.join(","))
    }

    /// Parse `to_text` output (all marks unsaved); None if malformed
    pub fn from_text(s: &str) -> Option<Changes> {
        let (ls, ds) = s.trim().split_once('/')?;
        let mut c = Changes::default();
        for r in ls.split(',').filter(|r| !r.is_empty()) {
            let (a, b) = r.split_once('-')?;
            let (a, b): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
            if a >= b || c.lines.last().is_some_and(|x| x.1 > a) {
                return None;
            }
            push_run(&mut c.lines, a, b, Mark::Unsaved);
        }
        for d in ds.split(',').filter(|d| !d.is_empty()) {
            let b: u64 = d.parse().ok()?;
            if c.dels.last().is_some_and(|x| x.0 >= b) {
                return None;
            }
            c.dels.push((b, Mark::Unsaved));
        }
        Some(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Mark::*;

    #[test]
    fn record_shift_and_undo_restore() {
        let mut c = Changes::default();
        // Type on line 5
        let (o1, n1) = c.record(5, 1, 1, Shape::Lines);
        assert_eq!(c.line(5), Some(Unsaved));
        // Paste two lines at the start of line 2: lines 2-3 new, old line 2 now line 4, line 5 now 7
        let (o2, n2) = c.record(2, 1, 3, Shape::KeepBottom);
        assert_eq!((c.line(2), c.line(3), c.line(4), c.line(7)), (Some(Unsaved), Some(Unsaved), None, Some(Unsaved)));
        // Undo the paste, then the typing
        c.splice(2, n2.n, &o2);
        assert_eq!((c.line(2), c.line(5)), (None, Some(Unsaved)));
        c.splice(5, n1.n, &o1);
        assert!(c.is_empty());
        // Redo both
        c.splice(5, o1.n, &n1);
        c.splice(2, o2.n, &n2);
        assert_eq!(c.line(7), Some(Unsaved));
    }

    #[test]
    fn deleted_lines_leave_a_marker() {
        let mut c = Changes::default();
        c.record(9, 1, 1, Shape::Lines);
        // Remove lines 3-4 from the start of line 3: old line 5 becomes line 3
        let (o, n) = c.record(3, 3, 1, Shape::DelAbove);
        assert_eq!((c.del(3), c.line(3), c.line(7)), (Some(Unsaved), None, Some(Unsaved)));
        c.save();
        assert_eq!((c.del(3), c.line(7)), (Some(Saved), Some(Saved)));
        // Undo past the save: restored lines are unsaved, the marker is gone
        c.splice(3, n.n, &o.unsaved());
        assert_eq!((c.del(3), c.line(3), c.line(5), c.line(9)), (None, Some(Unsaved), Some(Unsaved), Some(Saved)));
        // Empty line removed below line 0
        let mut c = Changes::default();
        c.record(0, 2, 1, Shape::DelBelow);
        assert_eq!((c.line(0), c.del(1)), (None, Some(Unsaved)));
    }

    #[test]
    fn enter_at_line_end_keeps_the_line() {
        let mut c = Changes::default();
        c.record(4, 1, 2, Shape::KeepTop);
        assert_eq!((c.line(4), c.line(5)), (None, Some(Unsaved)));
        // Typing on the new line merges into one run
        c.record(5, 1, 1, Shape::Lines);
        assert_eq!(c.extract(0, 10).lines, vec![(5, 6, Unsaved)]);
    }

    #[test]
    fn spans_in_one_pass() {
        let mut c = Changes::default();
        c.record(1, 1, 1, Shape::Lines);
        c.save();
        c.record(20, 1, 1, Shape::Lines);
        c.record(6, 2, 1, Shape::DelAbove); // marker at 6, line 20 -> 19
        // Two hits on line 3 (one span), one hit turning lines 8-9 into one line, one on line 12
        c.record_spans(&[(3, 3, 3, 3), (3, 3, 3, 3), (8, 9, 8, 8), (12, 12, 11, 11)]);
        assert_eq!(c.extract(0, 30).lines, vec![(1, 2, Saved), (3, 4, Unsaved), (8, 9, Unsaved), (11, 12, Unsaved), (18, 19, Unsaved)]);
        assert_eq!(c.del(6), Some(Unsaved));
        // Undo past save: marks back, replaced lines unsaved
        c.mark_unsaved(&[(1, 2), (3, 4), (3, 4)]);
        assert_eq!(c.line(1), Some(Unsaved));
    }

    #[test]
    fn text_round_trip_keeps_unsaved_only() {
        let mut c = Changes::default();
        c.record(1, 1, 1, Shape::Lines);
        c.save();
        c.record(4, 1, 3, Shape::Lines);
        c.record(10, 2, 1, Shape::DelAbove);
        let t = c.to_text();
        assert_eq!(t, "4-7/10");
        let back = Changes::from_text(&t).unwrap();
        assert_eq!((back.line(1), back.line(5), back.del(10)), (None, Some(Unsaved), Some(Unsaved)));
        assert_eq!(Changes::from_text("/").unwrap(), Changes::default());
        assert!(Changes::from_text("5-3/").is_none());
        assert!(Changes::from_text("1-3,2-4/").is_none());
    }
}
